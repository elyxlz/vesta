use bollard::models::{ContainerConfig, ContainerCreateBody};
use bollard::query_parameters::{
    BuildImageOptions, CommitContainerOptionsBuilder, CreateContainerOptions, CreateImageOptions,
    DownloadFromContainerOptions, ImportImageOptions, InspectContainerOptions,
    InspectNetworkOptionsBuilder, ListContainersOptions, ListImagesOptions,
    RemoveContainerOptions, RemoveImageOptions, RestartContainerOptions, StopContainerOptions,
    UploadToContainerOptions,
};
use bollard::Docker;
use bytes::Bytes;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

#[derive(Debug, Clone)]
pub enum DockerError {
    NotFound(String),
    AlreadyExists(String),
    NotRunning(String),
    BrokenState(String),
    InvalidName(String),
    BuildRequired(String),
    Failed(String),
}

impl std::fmt::Display for DockerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(s)
            | Self::AlreadyExists(s)
            | Self::NotRunning(s)
            | Self::BrokenState(s)
            | Self::InvalidName(s)
            | Self::BuildRequired(s)
            | Self::Failed(s) => write!(f, "{s}"),
        }
    }
}

impl std::error::Error for DockerError {}

impl From<bollard::errors::Error> for DockerError {
    fn from(e: bollard::errors::Error) -> Self {
        let msg = e.to_string();
        match e {
            bollard::errors::Error::DockerResponseServerError {
                status_code: 404, ..
            } => DockerError::NotFound(msg),
            bollard::errors::Error::DockerResponseServerError {
                status_code: 409, ..
            } => DockerError::AlreadyExists(msg),
            _ => DockerError::Failed(msg),
        }
    }
}

impl From<crate::claude_credential::CredentialError> for DockerError {
    fn from(e: crate::claude_credential::CredentialError) -> Self {
        DockerError::Failed(e.to_string())
    }
}

/// The agent image registry repository. The tag is vestad's own version (see
/// [`vesta_image`]), not a floating `:latest`, so the running agent image always
/// matches the vestad binary and its embedded agent core. This keeps the channel a
/// single knob (which version vestad targets) and removes the skew where `:latest`
/// could advance ahead of the running vestad.
pub const VESTA_IMAGE_REPO: &str = "ghcr.io/elyxlz/vesta";

/// The agent image this vestad pulls: `ghcr.io/elyxlz/vesta:vX.Y.Z` pinned to the
/// running vestad version. CI publishes this exact tag for every release (stable or
/// prerelease), so it exists on both channels.
pub fn vesta_image() -> String {
    format!("{}:v{}", VESTA_IMAGE_REPO, env!("CARGO_PKG_VERSION"))
}
pub const VESTA_LOG_PATH: &str = "/root/agent/logs/vesta.log";
pub const LOCAL_IMAGE_TAG: &str = "vesta:local";
/// Env var that pins the agent image, skipping the local build / registry pull.
/// Used by CI to test against an image built from the PR checkout.
pub const AGENT_IMAGE_ENV: &str = "VESTAD_AGENT_IMAGE";
const MAX_DOCKERFILE_SEARCH_DEPTH: usize = 5;
const AGENT_TOKEN_BYTES: usize = 32;
const NAME_MAX_LEN: usize = 32;
const DOCKER_DAEMON_PING_RETRIES: usize = 10;
/// The label `list_managed_agents` filters on: an agent's container carries it as "true", and the
/// throwaway export container a backup builds carries it as "false", so a leftover one can never be
/// read back as an agent.
const LABEL_MANAGED: &str = "vesta.managed";
const LABEL_USER: &str = "vesta.user";
const LABEL_AGENT_NAME: &str = "vesta.agent_name";
/// The most a credentials file may take as a tar archive; a real one is under 2 KB.
const CREDENTIAL_ARCHIVE_MAX_BYTES: usize = 64 * 1024;
/// The most each place of `claude_account.rs` may take. The CLI keeps a few copies of its file.
const ACCOUNT_ARCHIVE_MAX_BYTES: usize = 16 * 1024 * 1024;
const AGENT_CONFIG_PATH: &str = "/root/agent/data/config.json";
const AGENT_CONFIG_ARCHIVE_MAX_BYTES: usize = 1024 * 1024;

// --- Expected container config (single source of truth) ---

/// Host networking, which fleet containers predating per-agent networks still run under.
/// Test-only: it is what a test builds a drifted container from to exercise the rebuild
/// predicate that migrates such a container onto its own network.
#[cfg(test)]
const NETWORK_MODE: &str = "host";
/// Prefix for each agent's dedicated Docker bridge network. One network per agent gives full
/// inter-agent port-space isolation from Docker's own network boundary — no supplementary
/// iptables rule to maintain or forget.
const AGENT_NETWORK_PREFIX: &str = "vesta-agent-";
/// How an agent reaches vestad's own API and any host-local service (Plex, etc.): each agent
/// has its own network namespace, so the host is a distinct address rather than loopback.
/// This is that address's one owner. Written into each agent's env file as `BOX_HOST`
/// (`write_agent_env_file`, `update_all_agent_env_files`) so skills read it the same way they
/// read `VESTAD_PORT`/`AGENT_TOKEN`/`AGENT_NAME`, rather than hardcoding a hostname.
const AGENT_BOX_HOST: &str = "host.docker.internal";

/// The `--add-host` mapping for `AGENT_BOX_HOST`: Docker Engine >= 20.10's `host-gateway`
/// magic value, so it actually resolves to the host's bridge gateway inside the container.
fn host_docker_internal_mapping() -> String {
    format!("{AGENT_BOX_HOST}:host-gateway")
}

/// Marks an agent's egress sidecar and names the agent it serves. Deliberately not
/// `LABEL_MANAGED`, so `list_managed_agents` never lists a sidecar as an agent.
const LABEL_EGRESS_FOR: &str = "vesta.egress_for";
/// Marks a sidecar that carries a guest agent's filter (`guest_net.rs`).
const LABEL_GUEST_FILTER: &str = "vesta.guest_filter";
/// What a FUSE mount inside an agent needs. A guest agent goes without it: it is enough to load a
/// kernel program that sends packets around the filter.
const FUSE_CAPABILITY: &str = "SYS_ADMIN";
const GUEST_DROPPED_CAPABILITY: &str = "NET_RAW";
/// Processes and threads of a guest agent. An agent at work (a CLI with subagents, two browsers, its
/// daemons, a build that starts a thread for each core) stays in the low thousands.
const GUEST_PIDS_LIMIT: i64 = 8192;
/// The share of the host's memory a guest agent may take, in quarters. The rest keeps the host up.
const GUEST_MEMORY_QUARTERS: i64 = 3;
const FILTER_READY_TIMEOUT_SECS: u64 = 15;
const FILTER_READY_POLL_MS: u64 = 100;
/// Where the sidecar's TUN device comes from. A host without it cannot run the sidecar.
pub(crate) const TUN_DEVICE: &str = "/dev/net/tun";
/// Docker's network mode for a container that joins another container's network namespace.
pub(crate) const CONTAINER_NETWORK_PREFIX: &str = "container:";

/// User-scoped, matching `container_name`: Docker networks are a daemon-global namespace, so two
/// independent vestad instances on the same host provisioning an agent under the same name would
/// otherwise attach to the very same bridge network via `ensure_agent_network`'s idempotent
/// "already exists" path, reintroducing cross-tenant collision at the network layer.
pub(crate) fn agent_network_name(agent_name: &str) -> String {
    format!("{AGENT_NETWORK_PREFIX}{}-{agent_name}", crate::paths::current_user())
}

/// Idempotently ensure `agent_name`'s dedicated bridge network exists, returning its name.
/// "Already exists" is success, not an error — two overlapping reconcile passes can race here
/// harmlessly, same as the existing `ensure_constitution_file` idempotent-creation shape.
pub(crate) async fn ensure_agent_network(
    docker: &Docker,
    agent_name: &str,
) -> Result<String, DockerError> {
    let name = agent_network_name(agent_name);
    let inspect_opts = InspectNetworkOptionsBuilder::default().build();
    if docker.inspect_network(&name, Some(inspect_opts)).await.is_ok() {
        return Ok(name);
    }
    let create_opts = bollard::models::NetworkCreateRequest {
        name: name.clone(),
        driver: Some("bridge".to_string()),
        ..Default::default()
    };
    match docker.create_network(create_opts).await {
        // A concurrent reconcile pass created it between our inspect and create: treat as success.
        Ok(_)
        | Err(bollard::errors::Error::DockerResponseServerError { status_code: 409, .. }) => {
            Ok(name)
        }
        Err(e) => Err(DockerError::Failed(format!(
            "failed to create agent network {name}: {e}"
        ))),
    }
}

/// The default `bridge` network's gateway address on the host. Every per-agent network can
/// route to it regardless of Docker's isolation between user-defined networks, because it's a
/// host-owned address rather than another container; it's also what `AGENT_BOX_HOST`'s
/// `host-gateway` mapping resolves to inside every container. `run_server` binds vestad's API
/// here in addition to loopback, independent of `--expose-lan` (which only controls whether
/// other machines on the LAN can reach vestad), so agent-initiated calls (`register-service`,
/// `user-notification`, health checks) always have a reachable address from inside a container.
pub async fn resolve_docker_bridge_gateway(docker: &Docker) -> Result<std::net::Ipv4Addr, DockerError> {
    resolve_network_gateway(docker, "bridge").await
}

/// The host's IPv4 address on a bridge network.
async fn resolve_network_gateway(
    docker: &Docker,
    network: &str,
) -> Result<std::net::Ipv4Addr, DockerError> {
    let inspect_opts = InspectNetworkOptionsBuilder::default().build();
    docker
        .inspect_network(network, Some(inspect_opts))
        .await?
        .ipam
        .and_then(|ipam| ipam.config)
        .and_then(|configs| {
            configs
                .into_iter()
                .find_map(|config| config.gateway?.parse().ok())
        })
        .ok_or_else(|| DockerError::Failed(format!("network {network} has no IPv4 gateway")))
}

/// The container's IP on its own agent network, as seen by `docker inspect`. An agent that
/// joins its egress sidecar's namespace has no network of its own, so the address is the
/// sidecar's. `None` if the container isn't found, isn't attached yet, or inspect fails --
/// callers treat a `None` as "try again on the next reconcile/proxy call", never as fatal.
pub(crate) async fn resolve_bridge_ip(
    docker: &Docker,
    cname: &str,
    agent_name: &str,
) -> Option<String> {
    let mut info = docker.inspect_container(cname, None).await.ok()?;
    if let Some(holder) = network_holder_of(&info) {
        info = docker.inspect_container(&holder, None).await.ok()?;
    }
    let networks = info.network_settings?.networks?;
    let network_name = agent_network_name(agent_name);
    networks
        .get(&network_name)?
        .ip_address
        .clone()
        .filter(|ip| !ip.is_empty())
}
// on-failure (not unless-stopped) so Docker recovers genuine crashes but never auto-starts a
// stale container on daemon/host boot: vestad owns boot-start (reconcile -> rebuild -> start),
// so an agent that needs a rebuild is never reachable on its pre-update container. The bound caps
// a hard crash-loop so a wedged agent eventually stays down instead of thrashing forever.
const RESTART_MAX_RETRIES: i64 = 5;
const ENV_MOUNT_DEST: &str = "/run/vestad-env";
pub(crate) const CORE_MOUNT_DEST: &str = "/root/agent/core";
/// User-authored charter, bind-mounted read-only so the agent reads but cannot edit it.
/// Lives in host config (keyed by agent name), separate from the core-code mount, so
/// agent-code updates never touch it.
pub(crate) const CONSTITUTION_MOUNT_DEST: &str = "/root/agent/constitution.md";
/// vestad's per-host upstream snapshot repo, bind-mounted read-only so boxes `git fetch`
/// stock content locally (no network, no auth). Lives under /run, so the /root/agent/
/// git-noise INVARIANT below does not apply (same as `ENV_MOUNT_DEST`).
pub(crate) const UPSTREAM_MOUNT_DEST: &str = "/run/vesta-upstream";
// INVARIANT for any mount destination UNDER /root/agent/: the box's $HOME is a git
// checkout of the upstream snapshot, and a mount puts a file/dir on disk that the
// snapshot does not contain, so git reports it as untracked noise on every box unless
// it is gitignored in the snapshot (agent/core -> the root .gitignore's `/agent/core/`,
// agent/constitution.md -> agent/.gitignore's `/constitution.md`; both written by build-upstream.sh).
// Adding a new /root/agent/ mount without doing this dirties every box's tree. The
// upstream attach integration test (vestad/tests/server/upstream.rs) asserts a clean
// tree after attach and fails if you forget. (ENV_MOUNT_DEST is under /run, so exempt.)
pub(crate) const MOUNT_DESTS: &[&str] = &[
    ENV_MOUNT_DEST,
    CORE_MOUNT_DEST,
    CONSTITUTION_MOUNT_DEST,
    UPSTREAM_MOUNT_DEST,
];

fn claude_code_proxy_install_step() -> String {
    // Fresh images bake this in, but fleet upgrades recreate old writable layers from a snapshot
    // and never rerun the Dockerfile. Install the exact reviewed release on first boot of such a
    // snapshot; the next snapshot then preserves it. Both supported architectures are digest-pinned.
    let release = include_str!("../claude-code-proxy.env").trim();
    format!(
        r#"{release}
PROVIDER_KIND="$(python3 -c 'import json; print(json.load(open("/root/agent/data/config.json")).get("provider", {{}}).get("kind", ""))' 2>/dev/null || true)"
if [ "$PROVIDER_KIND" = "openai" ] && ! command -v claude-code-proxy >/dev/null 2>&1; then
  ARCH="$(dpkg --print-architecture)"
  case "$ARCH" in
    amd64) SHA256="$CLAUDE_CODE_PROXY_AMD64_SHA256" ;;
    arm64) SHA256="$CLAUDE_CODE_PROXY_ARM64_SHA256" ;;
    *) echo "unsupported claude-code-proxy architecture: $ARCH" >&2; false ;;
  esac
  ASSET="claude-code-proxy-linux-${{ARCH}}.tar.gz"
  TMP="$(mktemp)"
  curl -fsSL --connect-timeout 10 --max-time 120 "https://github.com/raine/claude-code-proxy/releases/download/v${{CLAUDE_CODE_PROXY_VERSION}}/${{ASSET}}" -o "$TMP" &&
    echo "${{SHA256}}  ${{TMP}}" | sha256sum -c - &&
    tar -xzf "$TMP" -C /usr/local/bin claude-code-proxy
  STATUS=$?
  rm -f "$TMP"
  [ "$STATUS" -eq 0 ]
fi"#
    )
}

pub(crate) fn agent_container_cmd() -> Vec<String> {
    let steps: [String; 7] = [
        "set -e".into(),
        // The engine venv is reached via PATH, never an exported UV_PROJECT_ENVIRONMENT (nor `uv
        // run`, which exports it): exported, it retargets every uv project, so a skill's `uv run`
        // re-syncs and can delete the engine venv. The core sync gets it scoped, since uv would
        // otherwise default to core/.venv, inside the read-only mount.
        "export PATH=\"/root/agent/.venv/bin:/root/.local/bin:/root/.claude/local/bin:$PATH\""
            .into(),
        ". /run/vestad-env".into(),
        ". ~/.bashrc || true".into(),
        claude_code_proxy_install_step(),
        "UV_PROJECT_ENVIRONMENT=/root/agent/.venv uv sync --frozen --project /root/agent/core"
            .into(),
        "cd /root/agent && exec .venv/bin/python -m core.main".into(),
    ];
    vec!["sh".into(), "-c".into(), steps.join("; \\\n")]
}

const CONTAINER_STOP_TIMEOUT_SECS: i32 = 10;
/// How long after its create a container that never started still belongs to what made it.
const CONTAINER_MAKING_TIME: time::Duration = time::Duration::minutes(5);
const CONTAINER_RESTART_TIMEOUT_SECS: i32 = 10;
/// `docker rm --force` can return before the container name is actually released, and a transient
/// daemon error can leave it present; poll-and-retry until it's gone so a follow-up create under the
/// same name (`rebuild_agent`) can't collide. Bounded so a genuinely stuck removal fails loudly.
const CONTAINER_REMOVE_MAX_ATTEMPTS: u32 = 5;
const CONTAINER_REMOVE_POLL_MS: u64 = 200;
/// Free space the Docker storage filesystem keeps beside the new image of a rebuild, so a full
/// disk can't corrupt a container's writable layer (events.db, session).
const MIN_RECONCILE_DISK_BYTES: u64 = 500_000_000; // 500 MB
const LOADED_IMAGE_PREFIX: &str = "Loaded image: ";

// Override bollard's 120s default to absorb slow image builds under CI contention.
const DOCKER_TIMEOUT_SECS: u64 = 600;
const DEFAULT_DOCKER_SOCKET: &str = "unix:///var/run/docker.sock";

#[derive(Debug, PartialEq, Clone, Copy)]
pub enum ContainerStatus {
    Running,
    Stopped,
    NotFound,
    Dead,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum AgentStatus {
    Alive,
    /// Authenticated and reachable, but first-start setup hasn't completed yet
    /// (the agent hasn't called `mark_setup_done`). Transient on a fresh agent;
    /// distinct from `Alive` so callers don't treat a half-provisioned agent as ready.
    SettingUp,
    Starting,
    NotAuthenticated,
    /// Reachable, but no provider is chosen yet (fresh agent, or signed out) — needs first sign-in,
    /// distinct from `NotAuthenticated` (a chosen provider whose credential is invalid/expired).
    Unprovisioned,
    /// A planned stop/start cycle vestad is performing (a user restart, an agent self-restart
    /// such as the nightly dream). Projected from the restart operation so clients render the
    /// cycle as one deliberate action instead of stopped then starting.
    Restarting,
    /// Container is being rebuilt (post-update reconcile, user rebuild, or a grant recreate).
    /// The snapshot takes minutes and the container is briefly removed, so without this state
    /// the agent would read as `Stopped`/gone and invite a manual restart mid-rebuild.
    Rebuilding,
    Stopped,
    Dead,
    NotFound,
}

impl AgentStatus {
    /// Human-readable form for terminal surfaces (the status banner): the
    /// `snake_case` wire name with spaces.
    pub fn human_text(self) -> &'static str {
        match self {
            AgentStatus::Alive => "alive",
            AgentStatus::SettingUp => "setting up",
            AgentStatus::Starting => "starting",
            AgentStatus::NotAuthenticated => "not authenticated",
            AgentStatus::Unprovisioned => "unprovisioned",
            AgentStatus::Restarting => "restarting",
            AgentStatus::Rebuilding => "rebuilding",
            AgentStatus::Stopped => "stopped",
            AgentStatus::Dead => "dead",
            AgentStatus::NotFound => "not found",
        }
    }

    /// True while the container is up with its WS/HTTP server bound and serving, in every state
    /// reaching it: the app-chat echo and the event stream are credential-independent, so an
    /// unauthenticated or unprovisioned agent still streams events and accepts relayed chat (the
    /// raw per-agent WS proxy this hub replaced served it regardless of auth). Excludes the
    /// transitional running states, which `dialable` covers, and every down state.
    pub fn serves_ws(self) -> bool {
        matches!(
            self,
            AgentStatus::Alive
                | AgentStatus::SettingUp
                | AgentStatus::NotAuthenticated
                | AgentStatus::Unprovisioned
        )
    }

    /// Whether vestad should be dialing this agent's WS tap: every state with a running (or
    /// imminently returning) container behind it. `Starting` is included deliberately, because
    /// the tap connecting is the very edge that ends it.
    pub fn dialable(self) -> bool {
        self.serves_ws() || matches!(self, AgentStatus::Starting | AgentStatus::Restarting)
    }

    /// Whether this is a settled state rather than one the agent is moving through. The
    /// lifecycle push advances only on stable observations, so transient boot, restart, and
    /// rebuild states can never masquerade as agent news.
    pub fn is_stable(self) -> bool {
        !matches!(
            self,
            AgentStatus::Starting | AgentStatus::Restarting | AgentStatus::Rebuilding
        )
    }
}

/// Live registry of agents whose container is mid-rebuild (stop → snapshot → remove → create).
/// `rebuild_agent` holds a mark for its duration and the boot reconcile pre-marks its whole
/// batch, so status derivation reports `Rebuilding` instead of `Stopped`/`NotFound` and the
/// mutating handlers can refuse to race the recreate. Marks are counted per agent, so the
/// reconcile's batch mark and `rebuild_agent`'s own mark nest safely.
#[derive(Debug, Clone, Default)]
pub struct RebuildTracker(std::sync::Arc<std::sync::Mutex<HashMap<String, u32>>>);

impl RebuildTracker {
    pub fn mark(&self, name: &str) -> RebuildMark {
        let mut counts = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        *counts.entry(name.to_string()).or_insert(0) += 1;
        RebuildMark {
            tracker: self.clone(),
            name: name.to_string(),
        }
    }

    pub fn is_rebuilding(&self, name: &str) -> bool {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(name)
    }

    pub fn names(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .keys()
            .cloned()
            .collect()
    }
}

/// RAII mark: dropping it (rebuild finished, failed, or abandoned) clears the agent's
/// rebuilding state, so no error path can leave an agent stuck reporting `Rebuilding`.
#[derive(Debug)]
pub struct RebuildMark {
    tracker: RebuildTracker,
    name: String,
}

impl Drop for RebuildMark {
    fn drop(&mut self) {
        let mut counts = self.tracker.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(count) = counts.get_mut(&self.name) {
            *count -= 1;
            if *count == 0 {
                counts.remove(&self.name);
            }
        }
    }
}

#[derive(Serialize, Clone)]
pub struct StatusJson {
    pub name: String,
    pub status: AgentStatus,
    pub booting: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub ws_port: u16,
}

/// The provider rate-limit window binding an agent, exactly as its `GET /status` reports it
/// (`snake_case`, the agent's JSON). `None` fields mean unknown, not unlimited: a bare 429 carries
/// neither the window name nor the reset instant.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct RateLimitedWindow {
    #[serde(default, deserialize_with = "crate::text::reported")]
    pub window: Option<String>,
    pub resets_at: Option<i64>,
}

#[derive(Serialize, Clone, PartialEq)]
pub struct ListEntry {
    pub name: String,
    pub status: AgentStatus,
    pub ws_port: u16,
    /// An `Alive` agent still working through its boot turns (migrations, sync, greeting): the
    /// API serves and chat queues durably, but clients label it as still waking up.
    #[serde(default)]
    pub booting: bool,
    /// The rate-limit window binding this agent, from its readiness flags: alive but unable to
    /// work until the window resets. Overlaid on the roster like `booting`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rate_limited: Option<RateLimitedWindow>,
    // Container start time; the web app watches it change to retire a "restart to apply" flag.
    // camelCase on the wire to match the web's AgentInfo; omitted when the agent has never started.
    #[serde(rename = "startedAt", skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
}

// --- Docker connection ---

/// The socket a stored `docker_socket` names, trimmed, or the system socket when it names none.
pub(crate) fn socket_or_default(docker_socket: Option<&str>) -> &str {
    docker_socket
        .map(str::trim)
        .filter(|socket| !socket.is_empty())
        .unwrap_or(DEFAULT_DOCKER_SOCKET)
}

/// The daemon socket vestad talks to, refused unless it is a `unix://` socket: vestad only
/// connects to a local daemon, and ignoring a remote one would split vestad across two daemons.
pub(crate) fn socket_for(docker_socket: Option<&str>) -> Result<String, DockerError> {
    let socket = socket_or_default(docker_socket);
    if socket.starts_with("unix://") {
        return Ok(socket.to_string());
    }
    Err(DockerError::Failed(format!(
        "docker socket {socket} is not supported: vestad only connects to a local unix socket (unix:///path/to/docker.sock)"
    )))
}

/// The filesystem path of a `unix://` socket.
pub(crate) fn socket_file(socket: &str) -> &std::path::Path {
    std::path::Path::new(socket.trim_start_matches("unix://"))
}

/// Export `docker_socket` from settings.json as this process's `DOCKER_HOST`, overriding any
/// inherited `DOCKER_HOST` or docker context, so `connect` and every docker CLI child reach one
/// daemon for the whole run. Call once at the top of `main`, before any thread exists.
pub fn export_docker_host() {
    let stored = crate::settings::read_settings().and_then(|settings| settings.docker_socket);
    std::env::set_var("DOCKER_HOST", socket_or_default(stored.as_deref()));
}

pub fn connect() -> Result<Docker, DockerError> {
    let socket = socket_for(std::env::var("DOCKER_HOST").ok().as_deref())?;
    Docker::connect_with_socket(&socket, DOCKER_TIMEOUT_SECS, bollard::API_DEFAULT_VERSION)
        .map_err(|e| DockerError::Failed(format!("failed to connect to docker at {socket}: {e}")))
}

pub async fn ensure_docker(docker: &Docker) -> Result<(), DockerError> {
    // First attempt — check for permission errors
    match docker.ping().await {
        Ok(_) => {}
        Err(e) => {
            let msg = e.to_string().to_lowercase();
            if msg.contains("permission denied") {
                return Err(DockerError::Failed(
                    "docker permission denied. add your user to the docker group:\n  \
                     sudo usermod -aG docker $USER\n  \
                     then log out and back in (or run: newgrp docker)"
                        .to_string(),
                ));
            }

            'retry: {
                for _ in 0..DOCKER_DAEMON_PING_RETRIES {
                    if docker.ping().await.is_ok() {
                        break 'retry;
                    }
                    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                }
                return Err(DockerError::Failed(
                    "docker daemon is not running. start it with: sudo systemctl start docker"
                        .into(),
                ));
            }
        }
    }

    Ok(())
}

pub fn ensure_docker_sync(docker: &Docker) -> Result<(), DockerError> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| DockerError::Failed(format!("failed to create runtime: {e}")))?;
    rt.block_on(ensure_docker(docker))
}

// --- Pure / sync helpers ---

pub fn container_name(name: &str) -> String {
    format!("vesta-{}-{}", crate::paths::current_user(), name)
}

/// Strip the `vesta-{user}-` prefix from a container name, falling back to the
/// raw name if it does not match. Modern containers carry the `vesta.agent_name`
/// label and prefer that; this is only used as a fallback in error paths.
pub fn name_from_cname(cname: &str) -> String {
    let user = crate::paths::current_user();
    let user_prefix = format!("vesta-{user}-");
    cname
        .strip_prefix(&user_prefix)
        .unwrap_or(cname)
        .to_string()
}

pub fn normalize_name(raw: &str) -> String {
    let s: String = raw
        .trim()
        .to_lowercase()
        .replace(|c: char| c.is_whitespace() || c == '_', "-")
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '-')
        .collect();
    let s = s.trim_matches('-').to_string();
    let mut result = String::new();
    let mut prev_hyphen = false;
    for c in s.chars() {
        if c == '-' {
            if !prev_hyphen {
                result.push(c);
            }
            prev_hyphen = true;
        } else {
            result.push(c);
            prev_hyphen = false;
        }
    }
    if result.len() > NAME_MAX_LEN {
        result.truncate(NAME_MAX_LEN);
        result = result.trim_end_matches('-').to_string();
    }
    result
}

pub fn validate_name(name: &str) -> Result<(), DockerError> {
    if name.is_empty() || name.len() > NAME_MAX_LEN {
        return Err(DockerError::InvalidName(
            "agent name must be 1-32 characters".into(),
        ));
    }
    let valid = if name.len() == 1 {
        name.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
    } else {
        let chars: Vec<char> = name.chars().collect();
        let first_last_ok = (chars[0].is_ascii_lowercase() || chars[0].is_ascii_digit())
            && (chars[chars.len() - 1].is_ascii_lowercase()
                || chars[chars.len() - 1].is_ascii_digit());
        let middle_ok = chars
            .iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '-');
        first_last_ok && middle_ok
    };
    if !valid {
        return Err(DockerError::InvalidName(
            "agent name must match [a-z0-9][a-z0-9-]*[a-z0-9]".into(),
        ));
    }
    Ok(())
}

// --- Tar helpers ---

fn tar_single_file(file_name: &str, content: &[u8]) -> Result<Vec<u8>, DockerError> {
    let mut builder = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header
        .set_path(file_name)
        .map_err(|e| DockerError::Failed(format!("tar header path: {e}")))?;
    header.set_size(content.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    builder
        .append(&header, content)
        .map_err(|e| DockerError::Failed(format!("tar append: {e}")))?;
    builder
        .into_inner()
        .map_err(|e| DockerError::Failed(format!("tar finish: {e}")))
}

pub async fn upload_to_container(
    docker: &Docker,
    cname: &str,
    container_dir: &str,
    file_name: &str,
    content: &[u8],
) -> Result<(), DockerError> {
    let tar_data = tar_single_file(file_name, content)?;
    docker
        .upload_to_container(
            cname,
            Some(UploadToContainerOptions {
                path: container_dir.to_string(),
                ..Default::default()
            }),
            bollard::body_full(Bytes::from(tar_data)),
        )
        .await?;
    Ok(())
}

/// The largest file vestad reads whole from a container; the agent rotates its log at 10 MB.
const CONTAINER_FILE_MAX_BYTES: usize = 64 * 1024 * 1024;

pub async fn download_from_container(
    docker: &Docker,
    cname: &str,
    container_path: &str,
) -> Option<String> {
    let stream = docker.download_from_container(
        cname,
        Some(DownloadFromContainerOptions {
            path: container_path.to_string(),
        }),
    );

    let mut bytes = Vec::new();
    let mut stream = std::pin::pin!(stream);
    while let Some(chunk) = stream.next().await {
        match chunk {
            Ok(data) => bytes.extend_from_slice(&data),
            Err(e) => {
                tracing::debug!(container = %cname, path = %container_path, error = %e, "download_from_container failed");
                return None;
            }
        }
        if bytes.len() > CONTAINER_FILE_MAX_BYTES {
            tracing::warn!(container = %cname, path = %container_path, "the file is too large to read");
            return None;
        }
    }

    let mut archive = tar::Archive::new(bytes.as_slice());
    let mut entries = archive.entries().ok()?;
    let entry = entries.next()?;
    let mut entry = entry.ok()?;
    let mut content = String::new();
    std::io::Read::read_to_string(&mut entry, &mut content).ok()?;
    let trimmed = content.trim().to_string();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

/// What Docker gives for a path in a container, as a tar archive.
enum Archive {
    Missing,
    /// Past the reader's limit, so that a file somebody filled inside the container cannot fill
    /// vestad's memory.
    TooLarge,
    Read(Vec<u8>),
}

async fn read_archive(docker: &Docker, cname: &str, container_path: &str, max_bytes: usize) -> Result<Archive, DockerError> {
    let options = DownloadFromContainerOptions { path: container_path.to_string() };
    let mut stream = std::pin::pin!(docker.download_from_container(cname, Some(options)));
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        match chunk.map_err(DockerError::from) {
            Ok(data) => bytes.extend_from_slice(&data),
            Err(DockerError::NotFound(_)) => return Ok(Archive::Missing),
            Err(e) => return Err(e),
        }
        if bytes.len() > max_bytes {
            return Ok(Archive::TooLarge);
        }
    }
    Ok(Archive::Read(bytes))
}

/// Read a small text file of a container, `None` when it has none. One past `max_bytes` reads as
/// empty text.
async fn read_small_file(
    docker: &Docker,
    cname: &str,
    container_path: &str,
    max_bytes: usize,
) -> Result<Option<String>, DockerError> {
    let bytes = match read_archive(docker, cname, container_path, max_bytes).await? {
        Archive::Missing => return Ok(None),
        Archive::TooLarge => return Ok(Some(String::new())),
        Archive::Read(bytes) => bytes,
    };
    let mut content = String::new();
    let mut archive = tar::Archive::new(bytes.as_slice());
    if let Some(Ok(mut entry)) = archive.entries().ok().and_then(|mut entries| entries.next()) {
        if std::io::Read::read_to_string(&mut entry, &mut content).is_err() {
            content.clear();
        }
    }
    Ok(Some(content))
}

/// The agent's own config store, `None` when it has none yet.
pub(crate) async fn read_agent_config(docker: &Docker, cname: &str) -> Result<Option<String>, DockerError> {
    read_small_file(docker, cname, AGENT_CONFIG_PATH, AGENT_CONFIG_ARCHIVE_MAX_BYTES).await
}

/// The Claude sign-in in a container's credentials file, if it is a real one.
pub(crate) async fn container_credential(
    docker: &Docker,
    cname: &str,
) -> Result<Option<crate::claude_credential::ClaudeCredential>, DockerError> {
    let file = read_container_credential(docker, cname).await?;
    Ok(file.as_deref().and_then(crate::claude_credential::ClaudeCredential::in_container))
}

async fn read_container_credential(docker: &Docker, cname: &str) -> Result<Option<String>, DockerError> {
    use crate::claude_credential::{CONTAINER_CREDENTIAL_DIR, CONTAINER_CREDENTIAL_FILE};
    let path = format!("{CONTAINER_CREDENTIAL_DIR}/{CONTAINER_CREDENTIAL_FILE}");
    read_small_file(docker, cname, &path, CREDENTIAL_ARCHIVE_MAX_BYTES).await
}

/// Whether a file of the CLI names the account of a sign-in.
async fn container_names_account(docker: &Docker, cname: &str) -> Result<bool, DockerError> {
    for place in crate::claude_account::places() {
        match read_archive(docker, cname, &place, ACCOUNT_ARCHIVE_MAX_BYTES).await? {
            Archive::TooLarge => return Ok(true),
            Archive::Read(archive) if crate::claude_account::is_named_in(&archive) => return Ok(true),
            Archive::Missing | Archive::Read(_) => {}
        }
    }
    Ok(false)
}

/// Whether a container holds any part of a Claude sign-in: the credential, or the account's name.
async fn container_holds_sign_in(docker: &Docker, cname: &str) -> Result<bool, DockerError> {
    Ok(container_credential(docker, cname).await?.is_some() || container_names_account(docker, cname).await?)
}

async fn remove_account(docker: &Docker, cname: &str) -> Result<(), DockerError> {
    use crate::claude_account::{clean_archive, without_account, CONFIG_FILE, HOME};
    let path = format!("{HOME}/{CONFIG_FILE}");
    let config = read_small_file(docker, cname, &path, ACCOUNT_ARCHIVE_MAX_BYTES).await?.unwrap_or_default();
    let archive = clean_archive(&without_account(&config))
        .map_err(|e| DockerError::Failed(format!("tar of the clean claude files: {e}")))?;
    let options = UploadToContainerOptions { path: HOME.to_string(), ..Default::default() };
    docker.upload_to_container(cname, Some(options), bollard::body_full(Bytes::from(archive))).await?;
    Ok(())
}

/// What a run of `seal_claude_credential` did.
#[derive(Debug)]
pub(crate) enum Seal {
    /// The container held no part of a real sign-in.
    Unchanged,
    /// A real sign-in left the container. `claude_residue.rs` has what else still holds it.
    Removed,
    /// The container holds a real sign-in, and the move failed.
    StillInside(DockerError),
}

/// Take the Claude sign-in of an agent out of its container: the credential goes to the gateway's
/// own file and leaves the placeholder, and what the CLI wrote about the account goes. An error
/// means that the container could not be read or checked.
pub(crate) async fn seal_claude_credential(
    docker: &Docker,
    agents_dir: &std::path::Path,
    name: &str,
    cname: &str,
) -> Result<Seal, DockerError> {
    let in_container = read_container_credential(docker, cname).await?;
    let is_real = in_container.as_deref().is_some_and(|file| crate::claude_credential::ClaudeCredential::in_container(file).is_some());
    let holds_sign_in = is_real || container_names_account(docker, cname).await?;
    match move_claude_sign_in(docker, agents_dir, name, cname, in_container.as_deref(), holds_sign_in).await {
        Ok(true) => Ok(Seal::Removed),
        Ok(false) => Ok(Seal::Unchanged),
        Err(e) if holds_sign_in => Ok(Seal::StillInside(e)),
        Err(e) => Err(e),
    }
}

/// Do what `claude_credential.rs` decides. The host writes come first and are durable, so a crash
/// leaves both copies and the next run finishes the move. Returns whether a real sign-in left.
async fn move_claude_sign_in(
    docker: &Docker,
    agents_dir: &std::path::Path,
    name: &str,
    cname: &str,
    in_container: Option<&str>,
    holds_sign_in: bool,
) -> Result<bool, DockerError> {
    use crate::claude_credential::{self as credential, SealPlan};
    let held = credential::held(agents_dir, name)?;
    let (new_file, leaves) = match credential::plan_seal(in_container, &held) {
        SealPlan::Nothing => (None, holds_sign_in),
        SealPlan::Move(found) => {
            if let Some(advice) = found.advice(crate::time_utils::now_epoch_millis()) {
                tracing::warn!(agent = %name, "{advice}");
            }
            let placeholder = found.placeholder_in(in_container.unwrap_or_default());
            credential::store(agents_dir, name, &credential::Held::Credential(found))?;
            (Some(placeholder), true)
        }
        SealPlan::Replace { file, removes_credential } => (Some(file), removes_credential || holds_sign_in),
    };
    if leaves {
        let info = docker.inspect_container(cname, None).await?;
        // A rebuild that stopped halfway can leave a snapshot that no container uses.
        let snapshots = rebuild_snapshots_by_agent(docker).await.remove(name).unwrap_or_default();
        let (Some(id), Some(image)) = (info.id, info.image) else {
            return Err(DockerError::Failed("docker names no image for the container".into()));
        };
        let images = std::iter::once(image).chain(snapshots.into_iter().map(|(_, tag)| tag));
        crate::claude_residue::add(agents_dir, name, &id, images)?;
    }
    if let Some(new_file) = new_file {
        upload_to_container(
            docker,
            cname,
            credential::CONTAINER_CREDENTIAL_DIR,
            credential::CONTAINER_CREDENTIAL_FILE,
            new_file.as_bytes(),
        )
        .await?;
    }
    if leaves {
        remove_account(docker, cname).await?;
        tracing::info!(agent = %name, "the claude sign-in is out of the container");
    }
    Ok(leaves)
}

/// The id of a container, `None` when there is none.
async fn container_id(docker: &Docker, cname: &str) -> Result<Option<String>, DockerError> {
    match docker.inspect_container(cname, None).await.map_err(DockerError::from) {
        Ok(info) => Ok(info.id),
        Err(DockerError::NotFound(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Whether the agent still has the container that held its credential. A write hides nothing of the
/// image below it, nor of the container's log, so only a rebuild finishes the move.
pub(crate) async fn container_awaits_rebuild(
    docker: &Docker,
    agents_dir: &std::path::Path,
    name: &str,
) -> Result<bool, DockerError> {
    let Some(residue) = crate::claude_residue::load(agents_dir, name)? else {
        return Ok(false);
    };
    Ok(container_id(docker, &container_name(name)).await?.is_some_and(|id| id == residue.container))
}

/// Remove the images that still hold the credential of an agent, once it no longer runs on them.
/// One that stays keeps its place in the record, so a later call tries it again.
pub(crate) async fn remove_credential_images(
    docker: &Docker,
    agents_dir: &std::path::Path,
    name: &str,
) -> Result<(), DockerError> {
    let Some(mut residue) = crate::claude_residue::load(agents_dir, name)? else {
        return Ok(());
    };
    if container_awaits_rebuild(docker, agents_dir, name).await? {
        return Ok(());
    }
    let mut last_error = None;
    for image in residue.images.clone() {
        match remove_if_it_holds_credential(docker, &image).await {
            Ok(()) => {
                residue.images.remove(&image);
            }
            Err(e) => last_error = Some(e),
        }
    }
    crate::claude_residue::store(agents_dir, name, &residue)?;
    last_error.map_or(Ok(()), Err)
}

/// The image is read through a container that never starts. The removal is not forced: Docker then
/// refuses for an image that a container uses, while a forced one only takes its name away.
async fn remove_if_it_holds_credential(docker: &Docker, image: &str) -> Result<(), DockerError> {
    let probe = format!("vesta-credential-probe-{}", crate::paths::current_user());
    ensure_container_removed(docker, &probe).await?;
    let options = CreateContainerOptions { name: Some(probe.clone()), ..Default::default() };
    let body = ContainerCreateBody {
        image: Some(image.to_string()),
        // An imported image has no command, and Docker creates no container without one.
        cmd: Some(vec!["true".to_string()]),
        labels: Some(HashMap::from([(LABEL_MANAGED.to_string(), "false".to_string())])),
        ..Default::default()
    };
    match docker.create_container(Some(options), body).await.map_err(DockerError::from) {
        Ok(_) => {}
        Err(DockerError::NotFound(_)) => return Ok(()),
        Err(e) => return Err(e),
    }
    let holds = container_holds_sign_in(docker, &probe).await;
    remove_container_force(docker, &probe).await?;
    if holds? {
        docker.remove_image(image, None::<RemoveImageOptions>, None).await?;
        tracing::info!(%image, "removed an old image that held a claude sign-in");
    }
    Ok(())
}

/// In guest mode, seal a container just created from an image that came from outside this run (a
/// backup, a bundle), and rebuild one that held a credential before the agent's first start.
pub(crate) async fn seal_new_container(
    docker: &Docker,
    env_config: &AgentEnvConfig,
    name: &str,
    user_mounts: &[crate::mounts::HostMount],
) -> Result<(), DockerError> {
    if !env_config.guest_mode {
        return Ok(());
    }
    match seal_claude_credential(docker, &env_config.agents_dir, name, &container_name(name)).await? {
        Seal::Unchanged => return Ok(()),
        Seal::Removed => {}
        Seal::StillInside(e) => return Err(e),
    }
    // The container is sealed already, so a failure here must not cost the user the restore. The
    // daemon's watch (`claude_guard.rs`) removes the image, and tries a failed rebuild again.
    let rebuilt = match rebuild_room(docker, name).await {
        room if room.is_too_small() => Err(room.refusal()),
        _ => Box::pin(rebuild_agent(docker, name, env_config, user_mounts, &RebuildTracker::default())).await,
    };
    if let Err(e) = rebuilt {
        tracing::error!(agent = %name, error = %e, "an image on this host still holds the agent's claude sign-in");
    }
    Ok(())
}

// --- Container query operations ---

pub struct ContainerInfo {
    pub status: ContainerStatus,
    pub port: Option<u16>,
    pub id: Option<String>,
    /// Container start time (RFC3339 from Docker `State.StartedAt`), `None` for one that has never
    /// started. Changes on every restart, so the web app uses it to retire a "restart to apply" flag.
    pub started_at: Option<String>,
}

// The Go zero time Docker reports for a container that has never started; not a real boot.
const NEVER_STARTED_AT: &str = "0001-01-01T00:00:00Z";

/// Read a value from a per-agent env file by key (e.g. "`WS_PORT`").
pub fn read_env_value(agents_dir: &std::path::Path, agent_name: &str, key: &str) -> Option<String> {
    let env_path = agents_dir.join(format!("{agent_name}.env"));
    let content = std::fs::read_to_string(&env_path).ok()?;
    let prefix = format!("{key}=");
    content
        .lines()
        .map(|line| line.strip_prefix("export ").unwrap_or(line))
        .find_map(|line| line.strip_prefix(&prefix).map(str::to_string))
}

pub(crate) fn container_info_from(
    cname: &str,
    info: &bollard::models::ContainerInspectResponse,
    agents_dir: Option<&std::path::Path>,
) -> ContainerInfo {
    let status = info
        .state
        .as_ref()
        .and_then(|s| s.status)
        .map_or(ContainerStatus::Stopped, |s| {
            let status_str = format!("{s:?}").to_lowercase();
            match status_str.as_str() {
                "running" | "restarting" | "paused" => ContainerStatus::Running,
                "dead" | "removing" => ContainerStatus::Dead,
                _ => ContainerStatus::Stopped,
            }
        });
    let id = info
        .id
        .as_ref()
        .map(|id| id.chars().take(12).collect::<String>());
    let name = info
        .config
        .as_ref()
        .and_then(|c| c.labels.as_ref())
        .and_then(|labels| labels.get(LABEL_AGENT_NAME).cloned())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| name_from_cname(cname));
    let port = agents_dir
        .and_then(|dir| read_env_value(dir, &name, "WS_PORT"))
        .and_then(|v| v.parse().ok());
    let started_at = info
        .state
        .as_ref()
        .and_then(|s| s.started_at.clone())
        .filter(|t| !t.is_empty() && t != NEVER_STARTED_AT);
    ContainerInfo {
        status,
        port,
        id,
        started_at,
    }
}

fn network_holder_of(info: &bollard::models::ContainerInspectResponse) -> Option<String> {
    info.host_config
        .as_ref()?
        .network_mode
        .as_deref()?
        .strip_prefix(CONTAINER_NETWORK_PREFIX)
        .map(str::to_string)
}

pub(crate) async fn inspect_container(
    docker: &Docker,
    cname: &str,
    agents_dir: Option<&std::path::Path>,
) -> ContainerInfo {
    match docker.inspect_container(cname, None).await {
        Ok(info) => container_info_from(cname, &info, agents_dir),
        Err(_) => ContainerInfo {
            status: ContainerStatus::NotFound,
            port: None,
            id: None,
            started_at: None,
        },
    }
}

pub async fn container_status(docker: &Docker, cname: &str) -> ContainerStatus {
    inspect_container(docker, cname, None).await.status
}

/// Reject the two terminal container states (`NotFound`, `Dead`) with their standard
/// errors, passing a live (`Running`/`Stopped`) status through. The single owner of the
/// "agent not found / broken state" wording and the shared precondition guard every
/// name-addressed lifecycle op repeats; `name` is the agent name used in the error text.
pub(crate) fn guard_alive(
    status: ContainerStatus,
    name: &str,
) -> Result<ContainerStatus, DockerError> {
    match status {
        ContainerStatus::NotFound => {
            Err(DockerError::NotFound(format!("agent '{name}' not found")))
        }
        ContainerStatus::Dead => Err(DockerError::BrokenState(format!(
            "agent '{name}' is in a broken state"
        ))),
        live => Ok(live),
    }
}

pub async fn ensure_exists(docker: &Docker, cname: &str) -> Result<(), DockerError> {
    guard_alive(
        container_status(docker, cname).await,
        &name_from_cname(cname),
    )
    .map(|_| ())
}

pub async fn ensure_running(docker: &Docker, cname: &str) -> Result<(), DockerError> {
    match guard_alive(
        container_status(docker, cname).await,
        &name_from_cname(cname),
    )? {
        ContainerStatus::Running => Ok(()),
        _ => Err(DockerError::NotRunning(format!(
            "agent '{}' is not running",
            name_from_cname(cname)
        ))),
    }
}

/// Read an environment variable from a container's config (baked-in env vars).
pub async fn read_container_env(docker: &Docker, cname: &str, key: &str) -> Option<String> {
    let info = docker.inspect_container(cname, None).await.ok()?;
    let envs = info.config?.env?;
    let prefix = format!("{key}=");
    envs.iter()
        .find(|e| e.starts_with(&prefix))
        .map(|e| e[prefix.len()..].to_string())
}

// --- Image and port operations ---

/// Relative path of the Dockerfile from the build context root.
pub const DOCKERFILE_REL: &str = "vestad/Dockerfile";

/// Locate the repo root (build context) by finding `vestad/Dockerfile`.
pub fn find_dockerfile() -> Result<std::path::PathBuf, DockerError> {
    let cwd = std::env::current_dir()
        .map_err(|_| DockerError::BuildRequired("cannot determine working directory".into()))?;
    if cwd.join(DOCKERFILE_REL).exists() {
        return Ok(cwd);
    }

    let exe = std::env::current_exe()
        .map_err(|_| DockerError::BuildRequired("cannot determine executable path".into()))?;
    let mut dir = exe.parent().map(std::path::Path::to_path_buf);
    let mut depth = 0;
    while let Some(d) = dir {
        if depth >= MAX_DOCKERFILE_SEARCH_DEPTH {
            break;
        }
        if d.join(DOCKERFILE_REL).exists() {
            return Ok(d);
        }
        dir = d.parent().map(std::path::Path::to_path_buf);
        depth += 1;
    }
    Err(DockerError::BuildRequired("--build requires vestad to have access to the Vesta source code (run vestad from the repo root, which must contain vestad/Dockerfile)".into()))
}

/// Build a tar archive of the given directory for use with `build_image`.
/// Respects `.dockerignore` if present. Uses `sparse(false)` to avoid GNU sparse
/// headers (type 83) which Docker's daemon cannot parse.
fn build_context_tar(context: &std::path::Path) -> Result<bytes::Bytes, DockerError> {
    fn visit_dir(
        builder: &mut tar::Builder<Vec<u8>>,
        base: &std::path::Path,
        dir: &std::path::Path,
        ignore: &Dockerignore,
    ) -> Result<(), DockerError> {
        let entries = std::fs::read_dir(dir).map_err(|e| {
            DockerError::Failed(format!("failed to read directory {}: {e}", dir.display()))
        })?;
        for entry in entries {
            let entry = entry.map_err(|e| {
                DockerError::Failed(format!("failed to read entry in {}: {e}", dir.display()))
            })?;
            let path = entry.path();
            let rel = path.strip_prefix(base).unwrap_or(&path);
            let rel_str = rel.to_string_lossy();

            if is_dockerignored(&rel_str, ignore) {
                continue;
            }

            let ft = entry.file_type().map_err(|e| {
                DockerError::Failed(format!("failed to stat {}: {e}", path.display()))
            })?;
            if ft.is_dir() {
                visit_dir(builder, base, &path, ignore)?;
            } else if ft.is_file() || ft.is_symlink() {
                builder.append_path_with_name(&path, rel).map_err(|e| {
                    DockerError::Failed(format!("failed to add {} to tar: {e}", path.display()))
                })?;
            }
        }
        Ok(())
    }

    let mut builder = tar::Builder::new(Vec::new());
    builder.sparse(false);
    builder.follow_symlinks(true);

    let ignore_patterns = load_dockerignore(context)?;

    visit_dir(&mut builder, context, context, &ignore_patterns)?;

    let tar_bytes = builder
        .into_inner()
        .map_err(|e| DockerError::Failed(format!("failed to finalize tar: {e}")))?;
    Ok(bytes::Bytes::from(tar_bytes))
}

/// Compiled `.dockerignore` patterns; `negated` holds each glob's `!` flag.
#[derive(Debug)]
struct Dockerignore {
    set: globset::GlobSet,
    negated: Vec<bool>,
}

/// Load and compile dockerignore patterns. Prefers `<dockerfile>.dockerignore`
/// next to the Dockerfile (Docker 20.10+ convention); falls back to a
/// `.dockerignore` at the build context root.
fn load_dockerignore(context: &std::path::Path) -> Result<Dockerignore, DockerError> {
    let text = std::fs::read_to_string(context.join(format!("{DOCKERFILE_REL}.dockerignore")))
        .or_else(|_| std::fs::read_to_string(context.join(".dockerignore")))
        .unwrap_or_default();
    let patterns: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect();
    compile_dockerignore(&patterns)
}

/// Compile dockerignore patterns into one `GlobSet`. Each pattern becomes two
/// globs, the pattern itself plus `<pattern>/**` so a matched directory also
/// ignores its contents; slash-free glob patterns get a `**/` prefix to match
/// filenames at any depth, while literals and slashed patterns anchor at the
/// context root.
fn compile_dockerignore(patterns: &[&str]) -> Result<Dockerignore, DockerError> {
    let mut builder = globset::GlobSetBuilder::new();
    let mut negated = Vec::with_capacity(patterns.len() * 2);
    for raw in patterns {
        let (negate, pat) = match raw.strip_prefix('!') {
            Some(rest) => (true, rest.trim()),
            None => (false, *raw),
        };
        let pat = pat.trim_end_matches('/');
        let anchored = if !pat.contains('/') && (pat.contains('*') || pat.contains('?')) {
            format!("**/{pat}")
        } else {
            pat.to_string()
        };
        let contents = format!("{anchored}/**");
        for glob in [anchored, contents] {
            let compiled = globset::GlobBuilder::new(&glob)
                .literal_separator(true)
                .build()
                .map_err(|e| {
                    DockerError::Failed(format!("invalid dockerignore pattern {raw:?}: {e}"))
                })?;
            builder.add(compiled);
            negated.push(negate);
        }
    }
    let set = builder.build().map_err(|e| {
        DockerError::Failed(format!("failed to compile dockerignore patterns: {e}"))
    })?;
    Ok(Dockerignore { set, negated })
}

/// Check if a relative path matches `.dockerignore` patterns.
/// Last matching pattern wins, honoring `!` negation.
fn is_dockerignored(rel_path: &str, ignore: &Dockerignore) -> bool {
    match ignore.set.matches(rel_path).last() {
        Some(&glob_idx) => !ignore.negated[glob_idx],
        None => false,
    }
}

async fn verify_image_runnable(image: &str) -> Result<(), DockerError> {
    let image = image.to_string();
    let output = tokio::task::spawn_blocking(move || {
        std::process::Command::new("docker")
            .args(["run", "--rm", &image, "/bin/true"])
            .output()
    })
    .await
    .map_err(|e| DockerError::Failed(format!("image sanity check task failed: {e}")))?
    .map_err(|e| DockerError::Failed(format!("image sanity check failed to run: {e}")))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr.to_lowercase().contains("exec format error") {
            return Err(DockerError::Failed(
                "image sanity check failed with 'exec format error'. \
                 docker may be using the containerd snapshotter, which corrupts multi-layer images.\n\
                 \n\
                 Check your storage driver: docker info --format '{{.Driver}}'\n\
                 If it shows 'overlayfs', add to /etc/docker/daemon.json and restart docker:\n\
                 \n\
                 {\n  \"features\": { \"containerd-snapshotter\": false },\n  \"storage-driver\": \"overlay2\"\n}".to_string()
            ));
        }
        return Err(DockerError::Failed(format!(
            "image sanity check failed: {stderr}"
        )));
    }

    Ok(())
}

pub async fn resolve_image(
    docker: &Docker,
    progress: &BuildProgress,
) -> Result<String, DockerError> {
    if let Ok(image) = std::env::var(AGENT_IMAGE_ENV) {
        tracing::info!(image = %image, "using agent image from {AGENT_IMAGE_ENV}");
        progress.set(BuildPhase::Pulling);
        verify_image_runnable(&image).await?;
        return Ok(image);
    }
    if let Ok(context) = find_dockerfile() {
        progress.set(BuildPhase::Building);
        let tar_body = build_context_tar(&context)?;
        let opts = BuildImageOptions {
            t: Some(LOCAL_IMAGE_TAG.to_string()),
            dockerfile: DOCKERFILE_REL.to_string(),
            q: true,
            rm: true,
            ..Default::default()
        };
        run_image_build(docker, opts, tar_body).await?;
        verify_image_runnable(LOCAL_IMAGE_TAG).await?;
        Ok(LOCAL_IMAGE_TAG.to_string())
    } else {
        progress.set(BuildPhase::Pulling);
        let image = vesta_image();
        let opts = CreateImageOptions {
            from_image: Some(image.clone()),
            ..Default::default()
        };
        let mut stream = docker.create_image(Some(opts), None, None);
        while let Some(msg) = stream.next().await {
            if let Err(e) = msg {
                return Err(DockerError::Failed(format!("failed to pull image: {e}")));
            }
        }
        verify_image_runnable(&image).await?;
        Ok(image)
    }
}

/// List agent names that have env files in the agents directory.
pub(crate) fn env_file_names(agents_dir: &std::path::Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(agents_dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            if !entry.file_type().ok()?.is_file() {
                return None;
            }
            let name = entry.file_name().to_str()?.to_string();
            name.strip_suffix(".env").map(std::string::ToString::to_string)
        })
        .collect()
}

/// A fresh ephemeral WS port for a new container. Each agent has its own network namespace
/// (see `ensure_agent_network`), so this port only needs to be free on the host at the moment
/// of allocation; it does not need to be reserved against any other agent's port.
pub fn allocate_port() -> Result<u16, DockerError> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")
        .map_err(|e| DockerError::Failed(format!("failed to bind port: {e}")))?;
    listener
        .local_addr()
        .map(|addr| addr.port())
        .map_err(|e| DockerError::Failed(format!("failed to get port: {e}")))
}

/// Read the agent's port and token from the per-agent env file in a single read.
pub fn read_agent_port_and_token(
    agent_name: &str,
    agents_dir: &std::path::Path,
) -> (Option<u16>, Option<String>) {
    let env_path = agents_dir.join(format!("{agent_name}.env"));
    match std::fs::read_to_string(&env_path) {
        Ok(content) => parse_agent_env(&content),
        Err(_) => (None, None),
    }
}

/// `read_agent_port_and_token` for async callers: the same single read through tokio's fs,
/// so a request handler never blocks the runtime on file IO.
pub async fn read_agent_port_and_token_async(
    agent_name: &str,
    agents_dir: &std::path::Path,
) -> (Option<u16>, Option<String>) {
    let env_path = agents_dir.join(format!("{agent_name}.env"));
    match tokio::fs::read_to_string(&env_path).await {
        Ok(content) => parse_agent_env(&content),
        Err(_) => (None, None),
    }
}

fn parse_agent_env(content: &str) -> (Option<u16>, Option<String>) {
    let mut port = None;
    let mut token = None;
    for line in content.lines() {
        let line = line.strip_prefix("export ").unwrap_or(line);
        if let Some(val) = line.strip_prefix("WS_PORT=") {
            port = val.parse().ok();
        } else if let Some(val) = line.strip_prefix("AGENT_TOKEN=") {
            token = Some(val.to_string());
        }
    }
    (port, token)
}

pub fn generate_agent_token() -> String {
    hex::encode(rand::random::<[u8; AGENT_TOKEN_BYTES]>())
}

// --- Per-agent env file ---

#[derive(Clone)]
pub struct AgentEnvConfig {
    pub config_dir: std::path::PathBuf,
    pub agents_dir: std::path::PathBuf,
    pub vestad_port: u16,
    pub vestad_tunnel: Option<String>,
    /// The advertised `https://<lan-ip>:<port>`, set only when the API is bound to the
    /// LAN (`--expose-lan`) and an IP was resolvable; a LAN URL written without that
    /// bind would be unreachable.
    pub vestad_lan_url: Option<String>,
    pub guest_mode: bool,
}

/// The user-facing base URL of the gateway, one value for scripts: the tunnel when one
/// exists, else the LAN URL. Written as `VESTAD_PUBLIC_URL`; this is its one owner.
pub(crate) fn vestad_public_url<'a>(
    vestad_tunnel: Option<&'a str>,
    vestad_lan_url: Option<&'a str>,
) -> Option<&'a str> {
    vestad_tunnel.or(vestad_lan_url)
}

/// Validate that the config and agents directories exist, are writable, and have
/// no stale entries (e.g. directories where files should be). Fails fast with a
/// clear error instead of producing cryptic permission errors later.
pub fn validate_config_dir(env_config: &AgentEnvConfig) -> Result<(), DockerError> {
    std::fs::create_dir_all(&env_config.agents_dir)
        .map_err(|e| DockerError::Failed(format!(
            "cannot create agents directory {}: {e} — check ownership (try: sudo chown -R $(whoami) {})",
            env_config.agents_dir.display(),
            env_config.config_dir.display(),
        )))?;

    // Check agents_dir is writable by writing a temp file
    let probe = env_config.agents_dir.join(".vestad-probe");
    std::fs::write(&probe, b"")
        .map_err(|e| DockerError::Failed(format!(
            "agents directory {} is not writable: {e} — check ownership (try: sudo chown -R $(whoami) {})",
            env_config.agents_dir.display(),
            env_config.config_dir.display(),
        )))?;
    std::fs::remove_file(&probe).ok();

    // Check for stale entries (directories where .env files should be)
    if let Ok(entries) = std::fs::read_dir(&env_config.agents_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if name_str.ends_with(".env") && path.is_dir() {
                tracing::warn!(
                    path = %path.display(),
                    "removing stale directory where env file should be"
                );
                std::fs::remove_dir_all(&path).map_err(|e| DockerError::Failed(format!(
                    "cannot remove stale directory {}: {e} — check ownership (try: sudo chown -R $(whoami) {})",
                    path.display(),
                    env_config.config_dir.display(),
                )))?;
            }
        }
    }

    Ok(())
}

/// Write a sourceable env file for a single agent. Returns the file path.
pub fn write_agent_env_file(
    env_config: &AgentEnvConfig,
    agent_name: &str,
    ws_port: u16,
    agent_token: &str,
) -> Result<std::path::PathBuf, DockerError> {
    std::fs::create_dir_all(&env_config.agents_dir)
        .map_err(|e| DockerError::Failed(format!("failed to create agents dir: {e}")))?;
    let env_path = env_config.agents_dir.join(format!("{agent_name}.env"));
    let mut content = format!(
        "export WS_PORT={ws_port}\n\
         export AGENT_NAME={agent_name}\n\
         export AGENT_TOKEN={agent_token}\n\
         export IS_SANDBOX=1\n\
         export VESTAD_PORT={}\n\
         export BOX_HOST={AGENT_BOX_HOST}\n\
         export VESTAD_HOSTNAME={}\n",
        env_config.vestad_port,
        crate::guest_mode::agent_hostname(env_config.guest_mode),
    );
    let mut append_optional = |key: &str, value: Option<&str>| {
        if let Some(v) = value {
            use std::fmt::Write;
            let _ = writeln!(content, "export {key}={v}");
        }
    };
    append_optional("VESTA_GUEST_MODE", env_config.guest_mode.then_some("1"));
    append_optional("VESTAD_TUNNEL", env_config.vestad_tunnel.as_deref());
    append_optional(
        "VESTAD_PUBLIC_URL",
        vestad_public_url(
            env_config.vestad_tunnel.as_deref(),
            env_config.vestad_lan_url.as_deref(),
        ),
    );
    // The control-plane base URL the agent's account/onboard skills call. Comes
    // from vestad's own env (the cloud-init managed.conf drop-in); absent on
    // self-hosted boxes. (The referral code is NOT forwarded here: it lives with
    // the control plane and the vesta-cloud skill reads it via GET /api/account.)
    append_optional(
        "VESTA_CLOUD_CONTROL_URL",
        std::env::var("VESTA_CLOUD_CONTROL_URL").ok().as_deref(),
    );
    // The env carries only identity; the agent owns model/provider/personality, timezone, and provider
    // auth in its config store (preferences) and .credentials.json (Claude OAuth blob).
    if std::fs::read_to_string(&env_path)
        .is_ok_and(|prev| prev == content)
    {
        return Ok(env_path);
    }
    std::fs::write(&env_path, &content)
        .map_err(|e| DockerError::Failed(format!("failed to write agent env file: {e}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&env_path, std::fs::Permissions::from_mode(0o600)).ok();
    }
    Ok(env_path)
}

fn delete_agent_env_file(agents_dir: &std::path::Path, agent_name: &str) {
    let env_path = agents_dir.join(format!("{agent_name}.env"));
    std::fs::remove_file(&env_path).ok();
}

/// Host path of an agent's constitution. Per-agent user data, separate from agent code,
/// so it survives code updates, rebuilds, and container destroy/restore.
pub fn constitution_host_path(
    agents_dir: &std::path::Path,
    agent_name: &str,
) -> std::path::PathBuf {
    agents_dir.join(format!("{agent_name}.constitution.md"))
}

/// Ensure the constitution file exists (empty by default) so it can be bind-mounted as a
/// file. Bind-mounting a missing host path would make Docker create a directory there.
fn ensure_constitution_file(
    agents_dir: &std::path::Path,
    agent_name: &str,
) -> Result<std::path::PathBuf, DockerError> {
    std::fs::create_dir_all(agents_dir)
        .map_err(|e| DockerError::Failed(format!("failed to create agents dir: {e}")))?;
    let path = constitution_host_path(agents_dir, agent_name);
    if !path.exists() {
        std::fs::write(&path, "")
            .map_err(|e| DockerError::Failed(format!("failed to create constitution file: {e}")))?;
    }
    Ok(path)
}

/// Read an agent's constitution, returning an empty string when unset.
pub fn read_constitution(
    agents_dir: &std::path::Path,
    agent_name: &str,
) -> Result<String, DockerError> {
    let path = constitution_host_path(agents_dir, agent_name);
    match std::fs::read_to_string(&path) {
        Ok(content) => Ok(content),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(DockerError::Failed(format!(
            "failed to read constitution: {e}"
        ))),
    }
}

/// Overwrite an agent's constitution in place. Writing in place (rather than rename) keeps
/// the inode stable so the read-only bind mount in a running container sees the new content;
/// the agent only re-reads it into its system prompt on restart.
pub fn write_constitution(
    agents_dir: &std::path::Path,
    agent_name: &str,
    content: &str,
) -> Result<(), DockerError> {
    let path = ensure_constitution_file(agents_dir, agent_name)?;
    std::fs::write(&path, content)
        .map_err(|e| DockerError::Failed(format!("failed to write constitution: {e}")))
}

fn delete_constitution_file(agents_dir: &std::path::Path, agent_name: &str) {
    std::fs::remove_file(constitution_host_path(agents_dir, agent_name)).ok();
}

/// Update `VESTAD_PORT`, `VESTAD_TUNNEL`, `BOX_HOST`, `VESTAD_HOSTNAME`,
/// `VESTAD_PUBLIC_URL`, and `VESTA_GUEST_MODE` in all existing per-agent env files. Called at vestad startup so
/// running containers pick up the current values on restart; this is how an agent
/// created before one of these vars existed converges onto it, with no separate
/// migration needed.
pub fn update_all_agent_env_files(
    agents_dir: &std::path::Path,
    vestad_port: u16,
    vestad_tunnel: Option<&str>,
    vestad_lan_url: Option<&str>,
    guest_mode: bool,
) {
    let hostname = crate::guest_mode::agent_hostname(guest_mode);
    for name in env_file_names(agents_dir) {
        let path = agents_dir.join(format!("{name}.env"));
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        let mut new_lines: Vec<String> = content
            .lines()
            .filter_map(|line| {
                let stripped = line.strip_prefix("export ").unwrap_or(line);
                if stripped.starts_with("VESTAD_PORT=")
                    || stripped.starts_with("VESTAD_TUNNEL=")
                    || stripped.starts_with("BOX_HOST=")
                    || stripped.starts_with("VESTAD_HOSTNAME=")
                    || stripped.starts_with("VESTAD_PUBLIC_URL=")
                    || stripped.starts_with("VESTA_GUEST_MODE=")
                {
                    return None; // re-appended below with the current values
                }
                Some(line.to_string())
            })
            .collect();
        new_lines.push(format!("export VESTAD_PORT={vestad_port}"));
        if let Some(url) = vestad_tunnel {
            new_lines.push(format!("export VESTAD_TUNNEL={url}"));
        }
        new_lines.push(format!("export BOX_HOST={AGENT_BOX_HOST}"));
        new_lines.push(format!("export VESTAD_HOSTNAME={hostname}"));
        if let Some(url) = vestad_public_url(vestad_tunnel, vestad_lan_url) {
            new_lines.push(format!("export VESTAD_PUBLIC_URL={url}"));
        }
        if guest_mode {
            new_lines.push("export VESTA_GUEST_MODE=1".to_string());
        }
        new_lines.push(String::new());
        let new_content = new_lines.join("\n");
        if new_content == content {
            continue;
        }
        std::fs::write(&path, new_content).ok();
    }
}

// --- Container listing ---

pub struct ManagedAgent {
    pub cname: String,
    pub agent_name: String,
}

/// List all managed containers owned by the current user, paired with the
/// agent name derived from the `vesta.agent_name` label (falling back to the
/// legacy `vesta-{user}-{agent}` naming scheme). One Docker call total.
pub async fn list_managed_agents(docker: &Docker) -> Vec<ManagedAgent> {
    let mut filters = HashMap::new();
    filters.insert("label".to_string(), vec!["vesta.managed=true".to_string()]);

    let opts = ListContainersOptions {
        all: true,
        filters: Some(filters),
        ..Default::default()
    };

    let Ok(containers) = docker.list_containers(Some(opts)).await else {
        return Vec::new();
    };

    let user = crate::paths::current_user();
    containers
        .into_iter()
        .filter_map(|c| {
            let names = c.names?;
            let cname = names.first()?.strip_prefix('/')?.to_string();
            let labels = c.labels.unwrap_or_default();
            let owner = labels.get(LABEL_USER).cloned().unwrap_or_default();
            if owner != user {
                return None;
            }
            let agent_name = labels
                .get(LABEL_AGENT_NAME)
                .cloned()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| name_from_cname(&cname));
            Some(ManagedAgent { cname, agent_name })
        })
        .collect()
}

// --- GPU detection ---

enum GpuStatus {
    Ready,
    NoRuntime,
    NoGpu,
}

async fn gpu_available(docker: &Docker) -> GpuStatus {
    let has_gpu = tokio::process::Command::new("nvidia-smi")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .await
        .is_ok_and(|s| s.success());

    if !has_gpu {
        return GpuStatus::NoGpu;
    }

    let has_runtime = docker
        .info()
        .await
        .ok()
        .and_then(|info| info.runtimes)
        .is_some_and(|runtimes| runtimes.contains_key("nvidia"));

    if has_runtime {
        GpuStatus::Ready
    } else {
        GpuStatus::NoRuntime
    }
}

const GPU_CAPABILITY: &str = "gpu";

async fn gpu_passthrough_ready(docker: &Docker) -> bool {
    matches!(gpu_available(docker).await, GpuStatus::Ready)
}

/// Docker refuses to start a container that asks for a GPU while the host's NVIDIA stack is
/// broken (a driver upgraded under a running kernel, say), so a request the host cannot serve
/// takes the agent down at its next start.
fn requests_gpu(info: &bollard::models::ContainerInspectResponse) -> bool {
    info.host_config
        .as_ref()
        .and_then(|h| h.device_requests.as_deref())
        .unwrap_or(&[])
        .iter()
        .filter_map(|request| request.capabilities.as_deref())
        .flatten()
        .flatten()
        .any(|capability| capability == GPU_CAPABILITY)
}

// --- Container lifecycle helpers (used by backup.rs) ---

pub async fn stop_container_with_timeout(
    docker: &Docker,
    cname: &str,
    timeout_secs: i32,
) -> Result<(), DockerError> {
    docker
        .stop_container(
            cname,
            Some(StopContainerOptions {
                t: Some(timeout_secs),
                signal: None,
            }),
        )
        .await?;
    Ok(())
}

/// Start a container, first starting the container whose network namespace it joins: Docker
/// refuses to start a joined container while that one is down (after a host reboot, both are).
pub async fn start_container(docker: &Docker, cname: &str) -> Result<(), DockerError> {
    let inspected = docker.inspect_container(cname, None).await;
    // A container keeps its binds and its network until it is recreated, and a disk without room
    // defers the recreate.
    if crate::guest_mode::enabled() && !inspected.as_ref().is_ok_and(isolated_from_host) {
        return Err(DockerError::Failed("its container was made without the isolation of guest mode, so it waits for its rebuild".into()));
    }
    if let Ok(info) = inspected {
        if let Some(holder) = network_holder_of(&info) {
            start_sidecar(docker, &holder, cname)
                .await
                .map_err(|e| DockerError::Failed(format!("its network did not start: {e}")))?;
        }
        // After the sidecar, whose start stops an agent that still runs and could write the file again.
        if crate::guest_mode::enabled() {
            let agent = info
                .config
                .as_ref()
                .and_then(|config| config.labels.as_ref())
                .and_then(|labels| labels.get(LABEL_AGENT_NAME));
            let agents_dir = crate::paths::config_dir_or_relative().join("agents");
            if let Some(name) = agent {
                if let Ok(Seal::StillInside(e)) | Err(e) = seal_claude_credential(docker, &agents_dir, name, cname).await {
                    return Err(DockerError::Failed(format!("its container may still hold a claude sign-in: {e}")));
                }
            }
        }
    }
    Ok(docker.start_container(cname, None).await?)
}

async fn start_if_stopped(docker: &Docker, container: &str) -> Result<(), DockerError> {
    if container_status(docker, container).await != ContainerStatus::Running {
        docker.start_container(container, None).await?;
    }
    Ok(())
}

/// Ensure a container carries the `on-failure:N` restart policy, updating in place (`docker
/// update`, no recreate) only when it differs. Migrates legacy `unless-stopped` agents at reconcile
/// without a snapshot. `unless-stopped` would auto-start the container on daemon boot, which would
/// defeat vestad owning boot-start; `on-failure` recovers crashes but never auto-starts on boot.
pub async fn ensure_on_failure_policy(docker: &Docker, cname: &str) -> Result<(), DockerError> {
    if container_restart_policy(docker, cname).await == "on-failure" {
        return Ok(());
    }
    let update = bollard::models::ContainerUpdateBody {
        restart_policy: Some(bollard::models::RestartPolicy {
            name: Some(bollard::models::RestartPolicyNameEnum::ON_FAILURE),
            maximum_retry_count: Some(RESTART_MAX_RETRIES),
        }),
        ..Default::default()
    };
    tracing::info!(container = %cname, "migrating restart policy to on-failure");
    docker
        .update_container(cname, update)
        .await
        .map_err(DockerError::from)
}

/// Read a container's current restart-policy name (lowercased + hyphenated, e.g. "on-failure" /
/// "unless-stopped"), or empty if unset.
pub async fn container_restart_policy(docker: &Docker, cname: &str) -> String {
    docker
        .inspect_container(cname, None)
        .await
        .ok()
        .and_then(|info| info.host_config)
        .and_then(|h| h.restart_policy)
        .and_then(|r| r.name)
        .map_or_default(|n| format!("{n:?}").to_lowercase().replace('_', "-"))
}

/// Commit the container's filesystem to a local image. Docker pauses the
/// container during the commit (a freeze of seconds), so the capture is
/// point-in-time consistent without stopping the agent.
pub async fn commit_container_to_image(
    docker: &Docker,
    cname: &str,
    image_repo: &str,
    image_tag: &str,
) -> Result<(), DockerError> {
    let options = CommitContainerOptionsBuilder::default()
        .container(cname)
        .repo(image_repo)
        .tag(image_tag)
        .pause(true)
        .build();
    docker
        .commit_container(options, ContainerConfig::default())
        .await
        .map_err(|e| DockerError::Failed(format!("docker commit failed: {e}")))?;
    Ok(())
}

/// Create (never start) a bare container from an image, as a `docker export` source.
pub async fn create_plain_container(
    docker: &Docker,
    image: &str,
    cname: &str,
) -> Result<(), DockerError> {
    let options = CreateContainerOptions {
        name: Some(cname.to_string()),
        ..Default::default()
    };
    // `docker commit` copies the agent's labels onto the image this is created from, managed label
    // included, so it is overridden here rather than inherited: a container this one leaves behind
    // must never enumerate as the agent it was made from.
    let body = ContainerCreateBody {
        image: Some(image.to_string()),
        labels: Some(HashMap::from([(
            LABEL_MANAGED.to_string(),
            "false".to_string(),
        )])),
        ..Default::default()
    };
    docker
        .create_container(Some(options), body)
        .await
        .map_err(|e| DockerError::Failed(format!("docker create for backup failed: {e}")))?;
    Ok(())
}

pub async fn remove_image(docker: &Docker, image: &str) -> Result<(), DockerError> {
    docker
        .remove_image(
            image,
            Some(RemoveImageOptions {
                force: true,
                ..Default::default()
            }),
            None,
        )
        .await?;
    Ok(())
}

/// Namespaces of the throwaway per-agent snapshot images that `rebuild_agent` / `rename_agent`
/// create via `docker export | docker import`. Only tags in one of these are ever auto-removed
/// -- never the base image, a pulled image, or a restore image.
const SNAPSHOT_IMAGE_PREFIXES: [&str; 3] =
    ["vesta-rebuild-", LEGACY_REBUILD_SNAPSHOT_PREFIX, "vesta-rename:"];

/// LEGACY(remove-when: no `vesta-rebuild:` tag is left on any host, i.e. every agent has rebuilt
/// once past the release carrying the user-scoped namespace): snapshots taken before the user moved
/// into the repository name. They are unattributable (a host runs agents for several users and the
/// tag names none), so they are never scanned -- only collected as a predecessor by
/// `remove_replaced_snapshot`, which drains them on each agent's next successful rebuild.
const LEGACY_REBUILD_SNAPSHOT_PREFIX: &str = "vesta-rebuild:";

/// The rebuild-snapshot namespace for this user. Containers are scoped by the `vesta.user` label;
/// images carry no labels we can filter on, so the owner lives in the repository name instead. That
/// is what makes a snapshot attributable, and an unattributable one is never touched.
fn rebuild_snapshot_prefix() -> String {
    format!("vesta-rebuild-{}:", crate::paths::current_user())
}

/// Remove the snapshot the just-replaced container was built from, so rebuilds and renames stop
/// leaving a trail of multi-GB images. Deliberately narrow: it only ever touches the single
/// predecessor snapshot (`prev`), and only when that tag is one of our throwaway snapshot images
/// -- pre-existing older snapshots are left untouched. Best-effort, so cleanup can never fail a
/// rebuild/rename that already succeeded.
async fn remove_replaced_snapshot(docker: &Docker, prev: Option<&str>, keep: &str) {
    let Some(prev) = prev else { return };
    if !is_removable_snapshot(prev, keep) {
        return;
    }
    match remove_image(docker, prev).await {
        Ok(()) => tracing::info!(image = %prev, "removed replaced snapshot image"),
        Err(e) => {
            tracing::warn!(image = %prev, error = %e, "could not remove replaced snapshot image");
        }
    }
}

/// The predecessor image is removable when it is one of our throwaway snapshot images and isn't
/// the tag the new container now depends on (a defensive guard -- the two never match in practice
/// because every snapshot tag carries a unique timestamp).
fn is_removable_snapshot(prev: &str, keep: &str) -> bool {
    prev != keep && is_snapshot_image(prev)
}

/// Whether `image` is one of our throwaway snapshot images, which a rebuild removes once replaced.
fn is_snapshot_image(image: &str) -> bool {
    SNAPSHOT_IMAGE_PREFIXES
        .iter()
        .any(|prefix| image.starts_with(prefix))
}

/// Split a rebuild snapshot tag into the agent it belongs to and the epoch it was taken at.
/// Agent names may contain `_`, so the timestamp is taken from the last segment and must parse.
fn parse_rebuild_snapshot(tag: &str) -> Option<(&str, u64)> {
    let rest = tag.strip_prefix(rebuild_snapshot_prefix().as_str())?;
    let (name, ts) = rest.rsplit_once('_')?;
    if name.is_empty() {
        return None;
    }
    Some((name, ts.parse().ok()?))
}

/// Every rebuild snapshot Docker currently holds, grouped by agent and ordered oldest first.
async fn rebuild_snapshots_by_agent(docker: &Docker) -> HashMap<String, Vec<(u64, String)>> {
    let Ok(images) = docker.list_images(None::<ListImagesOptions>).await else {
        return HashMap::new();
    };
    let mut by_agent: HashMap<String, Vec<(u64, String)>> = HashMap::new();
    for tag in images.into_iter().flat_map(|image| image.repo_tags) {
        if let Some((name, ts)) = parse_rebuild_snapshot(&tag) {
            by_agent.entry(name.to_string()).or_default().push((ts, tag));
        }
    }
    for snapshots in by_agent.values_mut() {
        snapshots.sort_unstable();
    }
    by_agent
}

/// Finish rebuilds that died between removing the old container and creating the new one. The
/// snapshot is that agent's only filesystem then, and reconcile discovers agents by listing
/// containers, so without this the agent is invisible to every later boot.
///
/// Only this user's namespace is scanned, so every tag here is ours and a missing env file means
/// the agent was destroyed rather than that it belongs to someone else.
///
/// Returns the agents that still have no container, each with the reason.
async fn resume_interrupted_rebuilds(
    docker: &Docker,
    env_config: &AgentEnvConfig,
    mounts_for: &(dyn Fn(&str) -> Vec<crate::mounts::HostMount> + Send + Sync),
) -> BTreeMap<String, String> {
    let mut unresumed = BTreeMap::new();
    for (name, snapshots) in rebuild_snapshots_by_agent(docker).await {
        if container_status(docker, &container_name(&name)).await != ContainerStatus::NotFound {
            continue;
        }
        if !env_config.agents_dir.join(format!("{name}.env")).is_file() {
            tracing::info!(agent = %name, "snapshots left by a destroyed agent, collecting");
            remove_snapshots(docker, snapshots.iter().map(|(_, tag)| tag.as_str())).await;
            continue;
        }
        if let Err(e) = resume_rebuild(docker, env_config, &name, &mounts_for(&name)).await {
            tracing::error!(agent = %name, error = %e, "could not resume interrupted rebuild; vestad keeps the snapshot and tries again");
            unresumed.insert(name, e.to_string());
        }
    }
    unresumed
}

fn outdated_snapshots_path(agents_dir: &std::path::Path, name: &str) -> std::path::PathBuf {
    agents_dir.join(format!("{name}.snapshots-outdated-until"))
}

/// Record that no rebuild snapshot taken until now is the agent's present state. A restore calls it
/// before it removes the container, since the agent's last snapshot can be weeks old.
pub(crate) fn outdate_snapshots(agents_dir: &std::path::Path, name: &str) -> Result<(), DockerError> {
    let now = crate::time_utils::now_epoch_secs().to_string();
    crate::claude_credential::write_host_file(&outdated_snapshots_path(agents_dir, name), &now)
        .map_err(|e| DockerError::Failed(e.to_string()))
}

fn snapshots_outdated_until(agents_dir: &std::path::Path, name: &str) -> Result<u64, DockerError> {
    let stored = crate::claude_credential::read_host_file(&outdated_snapshots_path(agents_dir, name))
        .map_err(|e| DockerError::Failed(e.to_string()))?;
    let Some(stored) = stored else { return Ok(0) };
    stored.parse().map_err(|_| DockerError::Failed("the time of its last restore is unreadable; restore a backup".into()))
}

/// Make the container again of an agent whose rebuild removed the old one and then failed.
pub(crate) async fn resume_rebuild(
    docker: &Docker,
    env_config: &AgentEnvConfig,
    name: &str,
    user_mounts: &[crate::mounts::HostMount],
) -> Result<(), DockerError> {
    let mut snapshots = rebuild_snapshots_by_agent(docker).await.remove(name).unwrap_or_default();
    let outdated_until = snapshots_outdated_until(&env_config.agents_dir, name)?;
    snapshots.retain(|(taken_at, _)| *taken_at > outdated_until);
    let Some((_, newest)) = snapshots.last() else {
        return Err(DockerError::Failed("it has no container, and no image of its own to make one from; restore a backup".into()));
    };
    let port = read_env_value(&env_config.agents_dir, name, "WS_PORT")
        .and_then(|value| value.parse::<u16>().ok())
        .ok_or_else(|| DockerError::Failed("its env file has no port".into()))?;
    tracing::info!(agent = %name, image = %newest, "resuming interrupted rebuild from snapshot");
    let spec = ContainerSpec { cname: &container_name(name), image: newest, port, agent_name: name, user_mounts };
    create_container(docker, env_config, spec)
        .await
        .map_err(|e| DockerError::Failed(format!("its rebuild stopped halfway: {e}")))?;
    tracing::info!(agent = %name, "interrupted rebuild resumed");
    let superseded = snapshots.iter().rev().skip(1).map(|(_, tag)| tag.as_str());
    remove_snapshots(docker, superseded).await;
    Ok(())
}

async fn remove_snapshots<'a>(docker: &Docker, tags: impl Iterator<Item = &'a str>) {
    for tag in tags {
        match remove_image(docker, tag).await {
            Ok(()) => tracing::info!(image = %tag, "removed superseded rebuild snapshot"),
            Err(e) => tracing::warn!(image = %tag, error = %e, "could not remove rebuild snapshot"),
        }
    }
}

/// LEGACY(remove-when: 2027-08-01; only `import_legacy` consumes docker-load tars, and every
/// other capture path now moves flat filesystem tars through `import_container_fs_tar_cmd`):
/// import a Docker image from a byte stream of a `docker save` tar, gzip-compressed or not
/// (Docker's load API accepts both natively). Returns the loaded image name
/// (e.g. "vesta-backup:name_12345").
pub async fn load_image_from_stream<S, E>(
    docker: &Docker,
    byte_stream: S,
) -> Result<String, DockerError>
where
    S: futures_util::Stream<Item = Result<Bytes, E>> + Send + 'static,
    E: Into<Box<dyn std::error::Error + Send + Sync>> + 'static,
{
    let opts = ImportImageOptions {
        ..Default::default()
    };
    let mut stream = docker.import_image_stream(opts, byte_stream, None);
    let mut loaded_image = String::new();
    while let Some(msg) = stream.next().await {
        let info = msg.map_err(|e| DockerError::Failed(format!("import failed: {e}")))?;
        // The daemon reports the loaded tag on the `stream` field (not `status`), terminated
        // with a newline meant for direct terminal output: {"stream":"Loaded image: name:tag\n"}.
        if let Some(line) = info.stream {
            if let Some(name) = line.trim_end().strip_prefix(LOADED_IMAGE_PREFIX) {
                loaded_image = name.to_string();
            }
        }
    }

    if loaded_image.is_empty() {
        return Err(DockerError::Failed(
            "could not determine loaded image from import".into(),
        ));
    }
    Ok(loaded_image)
}

/// LEGACY(remove-when: 2027-08-01; plain-image files from the removed `vestad backup export` are
/// by then over a year stale): the one caller of `load_image_from_stream`, and it goes when the
/// legacy import that calls it goes. Imports a Docker image from a tar file (replaces
/// `gunzip | docker load`), streaming rather than buffering it in memory.
pub async fn load_image_from_file(
    docker: &Docker,
    input: &std::path::Path,
) -> Result<String, DockerError> {
    let file = tokio::fs::File::open(input)
        .await
        .map_err(|e| DockerError::Failed(format!("failed to open input file: {e}")))?;
    let byte_stream =
        tokio_util::codec::FramedRead::new(file, tokio_util::codec::BytesCodec::new())
            .map(|r| r.map(bytes::BytesMut::freeze));
    load_image_from_stream(docker, byte_stream).await
}

/// A container run to completion for a single command, never restarted or kept around.
pub struct OneshotSpec<'a> {
    pub image: &'a str,
    pub cname: &'a str,
    pub cmd: Vec<String>,
    /// Full `host:container:ro,z` bind strings.
    pub ro_binds: Vec<String>,
}

/// Create, start, and wait out a one-shot container, returning its exit status code. Network
/// isolated (`network_mode: "none"`) and carries no restart policy, since it exists only to run
/// `spec.cmd` and exit. On success the caller removes the container; every failure past creation
/// force-removes it before returning, so a retry never collides on the name.
pub async fn run_oneshot_container(
    docker: &Docker,
    spec: OneshotSpec<'_>,
    timeout_secs: u64,
) -> Result<i64, DockerError> {
    let options = CreateContainerOptions {
        name: Some(spec.cname.to_string()),
        ..Default::default()
    };
    // A throwaway container must never enumerate as an agent. It may run from an image committed
    // off one, which carries that agent's labels, managed label included, so the create overrides
    // the label rather than inheriting it.
    let body = ContainerCreateBody {
        image: Some(spec.image.to_string()),
        cmd: Some(spec.cmd),
        labels: Some(HashMap::from([(
            LABEL_MANAGED.to_string(),
            "false".to_string(),
        )])),
        host_config: Some(bollard::models::HostConfig {
            binds: Some(spec.ro_binds),
            network_mode: Some("none".into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    docker
        .create_container(Some(options), body)
        .await
        .map_err(|e| DockerError::Failed(format!("docker create for oneshot failed: {e}")))?;

    if let Err(e) = docker.start_container(spec.cname, None).await {
        remove_container_force(docker, spec.cname).await?;
        return Err(DockerError::Failed(format!(
            "docker start for oneshot failed: {e}"
        )));
    }

    let mut wait_stream = docker
        .wait_container(spec.cname, None::<bollard::query_parameters::WaitContainerOptions>);
    let wait_result = tokio::time::timeout(
        std::time::Duration::from_secs(timeout_secs),
        wait_stream.next(),
    )
    .await;

    // Every branch past this point has an already-created (and started) container to clean up:
    // only the success path leaves it for the caller to remove.
    match wait_result {
        Err(_) => {
            remove_container_force(docker, spec.cname).await?;
            Err(DockerError::Failed(format!(
                "oneshot container timed out after {timeout_secs}s"
            )))
        }
        Ok(Some(Ok(response))) => Ok(response.status_code),
        Ok(Some(Err(bollard::errors::Error::DockerContainerWaitError { code, .. }))) => Ok(code),
        Ok(Some(Err(e))) => {
            remove_container_force(docker, spec.cname).await?;
            Err(DockerError::Failed(format!("oneshot container wait failed: {e}")))
        }
        Ok(None) => {
            remove_container_force(docker, spec.cname).await?;
            Err(DockerError::Failed(
                "oneshot container wait stream ended with no response".into(),
            ))
        }
    }
}

pub async fn container_size_rw(docker: &Docker, cname: &str) -> Option<u64> {
    let info = docker
        .inspect_container(cname, Some(InspectContainerOptions { size: true }))
        .await
        .ok()?;
    info.size_rw.and_then(|size| u64::try_from(size).ok())
}

/// Total size of the container's root filesystem (image layers + writable layer). An upper
/// bound on what `docker export` streams: a file deleted or rewritten since the image was
/// built still counts here, which is the dead weight compaction reclaims.
pub async fn container_size_root_fs(docker: &Docker, cname: &str) -> Option<u64> {
    let info = docker
        .inspect_container(cname, Some(InspectContainerOptions { size: true }))
        .await
        .ok()?;
    info.size_root_fs.and_then(|size| u64::try_from(size).ok())
}

pub async fn container_created(docker: &Docker, cname: &str) -> Option<String> {
    let info = docker.inspect_container(cname, None).await.ok()?;
    info.created
}

pub async fn remove_container_force(docker: &Docker, cname: &str) -> Result<(), DockerError> {
    docker
        .remove_container(
            cname,
            Some(RemoveContainerOptions {
                force: true,
                v: false,
                link: false,
            }),
        )
        .await?;
    Ok(())
}

/// Force-remove a container and confirm it is actually gone before returning. Needed when the name
/// is reused immediately after (`rebuild_agent` recreates under the same name): a bare force-remove
/// can return before the name frees, and a transient daemon error can leave the container present —
/// either makes the follow-up create collide on the name and silently leaves the agent down. Retry
/// the remove and poll until docker no longer reports it; error out loudly if it never disappears
/// rather than letting the caller hit a confusing name conflict.
pub async fn ensure_container_removed(docker: &Docker, cname: &str) -> Result<(), DockerError> {
    for _ in 0..CONTAINER_REMOVE_MAX_ATTEMPTS {
        if container_status(docker, cname).await == ContainerStatus::NotFound {
            return Ok(());
        }
        // Per-attempt remove is best-effort: the authoritative signal is the status check above, so
        // a transient error just means we retry; a persistent one falls through to the loud error.
        let _ = docker
            .remove_container(
                cname,
                Some(RemoveContainerOptions {
                    force: true,
                    v: false,
                    link: false,
                }),
            )
            .await;
        tokio::time::sleep(std::time::Duration::from_millis(CONTAINER_REMOVE_POLL_MS)).await;
    }
    if container_status(docker, cname).await == ContainerStatus::NotFound {
        return Ok(());
    }
    Err(DockerError::Failed(format!(
        "container {cname} still present after {CONTAINER_REMOVE_MAX_ATTEMPTS} force-remove attempts"
    )))
}

// --- Egress sidecar ---

fn egress_failed(e: impl std::fmt::Display) -> DockerError {
    DockerError::Failed(e.to_string())
}

/// Make sure the pinned sing-box image exists locally, importing it on first use. Returns its tag.
pub(crate) async fn ensure_egress_image(docker: &Docker) -> Result<String, DockerError> {
    let tag = crate::egress_net::image_tag();
    if docker.inspect_image(&tag).await.is_ok() {
        return Ok(tag);
    }
    tracing::info!(image = %tag, "installing the egress image");
    let tar = crate::egress_net::fetch_image_tar(&reqwest::Client::new())
        .await
        .map_err(egress_failed)?;
    import_image_tar(tar, &tag).await?;
    Ok(tag)
}

async fn import_image_tar(tar: Vec<u8>, tag: &str) -> Result<(), DockerError> {
    use tokio::io::AsyncWriteExt;
    let mut child = tokio::process::Command::from(import_container_fs_tar_cmd(tag))
        .spawn()
        .map_err(|e| DockerError::Failed(format!("failed to spawn docker import: {e}")))?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| DockerError::Failed("docker import has no stdin".to_string()))?;
    stdin
        .write_all(&tar)
        .await
        .map_err(|e| DockerError::Failed(format!("failed to feed docker import: {e}")))?;
    drop(stdin);
    let output = child
        .wait_with_output()
        .await
        .map_err(|e| DockerError::Failed(format!("docker import did not finish: {e}")))?;
    finish_import_output(&output)
}

/// Run a build whose context is already packed, reading its output to the end.
async fn run_image_build(
    docker: &Docker,
    options: BuildImageOptions,
    context: Bytes,
) -> Result<(), DockerError> {
    let mut stream = docker.build_image(options, None, Some(bollard::body_full(context)));
    while let Some(message) = stream.next().await {
        let info = message.map_err(|e| DockerError::Failed(format!("image build failed: {e}")))?;
        if let Some(error) = info.error_detail.and_then(|detail| detail.message) {
            return Err(DockerError::Failed(format!("image build failed: {error}")));
        }
    }
    Ok(())
}

/// Make sure the guest sidecar's image exists locally, building it on first use.
async fn ensure_guest_image(docker: &Docker) -> Result<(), DockerError> {
    let tag = crate::egress_net::guest_image_tag();
    if docker.inspect_image(&tag).await.is_ok() {
        return Ok(());
    }
    tracing::info!(image = %tag, "building the guest network image");
    let context = crate::egress_net::fetch_guest_build_context(&reqwest::Client::new())
        .await
        .map_err(egress_failed)?;
    let options = BuildImageOptions {
        t: Some(tag),
        dockerfile: crate::egress_net::GUEST_DOCKERFILE.to_string(),
        q: true,
        rm: true,
        ..Default::default()
    };
    run_image_build(docker, options, context.into()).await
}

/// The public IPv4 addresses this host holds now.
pub(crate) fn host_public_addresses() -> Result<BTreeSet<std::net::Ipv4Addr>, DockerError> {
    let interfaces = nix::ifaddrs::getifaddrs()
        .map_err(|e| DockerError::Failed(format!("cannot list the host's addresses: {e}")))?;
    Ok(crate::guest_net::public_addresses(
        interfaces.filter_map(|interface| Some(interface.address?.as_sockaddr_in()?.ip())),
    ))
}

async fn run_in_sidecar<Arg: AsRef<std::ffi::OsStr>>(
    sidecar: &str,
    command: impl IntoIterator<Item = Arg>,
) -> Result<std::process::Output, DockerError> {
    let limit = std::time::Duration::from_secs(FILTER_READY_TIMEOUT_SECS);
    answer_within(limit, tokio::process::Command::new("docker").args(["exec", sidecar]).args(command)).await
}

/// A Docker that does not answer is an error, so the start of a guest agent never waits forever.
async fn answer_within(
    limit: std::time::Duration,
    command: &mut tokio::process::Command,
) -> Result<std::process::Output, DockerError> {
    tokio::time::timeout(limit, command.kill_on_drop(true).output())
        .await
        .map_err(|_| DockerError::Failed("the guest network filter did not answer in time".into()))?
        .map_err(|e| DockerError::Failed(format!("failed to run docker exec: {e}")))
}

/// Make the filter in a running guest `sidecar` refuse the host's public `addresses`.
pub(crate) async fn refuse_host_addresses(
    sidecar: &str,
    addresses: &BTreeSet<std::net::Ipv4Addr>,
) -> Result<(), DockerError> {
    let output = run_in_sidecar(sidecar, crate::guest_net::host_addresses_command(addresses)).await?;
    if !output.status.success() {
        return Err(DockerError::Failed(format!(
            "the guest network filter did not take the host's addresses: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(())
}

/// What `agent_name`'s sidecar must look like now: its image and its command, which carries a
/// guest agent's filter rules. One that differs counts as absent, so its agent is rebuilt.
struct SidecarLayout {
    image: String,
    command: Vec<String>,
}

/// The layout for `egress`, or `None` when the agent needs no sidecar and joins its own network.
async fn sidecar_layout(
    docker: &Docker,
    env_config: &AgentEnvConfig,
    agent_name: &str,
    egress: Egress,
) -> Result<Option<SidecarLayout>, DockerError> {
    let busybox = crate::egress::BUSYBOX_IN_IMAGE;
    let program = match egress {
        // Busybox first drops the shared namespace's direct default route into a table only
        // sing-box's own marked sockets can reach, then execs sing-box (see egress::init_script).
        Egress::Proxied => vec![busybox, "sh", crate::egress::EGRESS_INIT_IN_IMAGE],
        Egress::Direct if env_config.guest_mode => vec![busybox, "sleep", "infinity"],
        Egress::Direct => return Ok(None),
    };
    let program: Vec<String> = program.into_iter().map(str::to_string).collect();
    if !env_config.guest_mode {
        return Ok(Some(SidecarLayout {
            image: crate::egress_net::image_tag(),
            command: program,
        }));
    }
    let network = ensure_agent_network(docker, agent_name).await?;
    let vestad = std::net::SocketAddrV4::new(
        resolve_docker_bridge_gateway(docker).await?,
        env_config.vestad_port,
    );
    let rules = crate::guest_net::filter_rules(
        vestad,
        resolve_network_gateway(docker, &network).await?,
    );
    Ok(Some(SidecarLayout {
        image: crate::egress_net::guest_image_tag(),
        command: crate::guest_net::filtered_command(&rules, &program),
    }))
}

fn carries_guest_filter(info: &bollard::models::ContainerInspectResponse) -> bool {
    info.config
        .as_ref()
        .and_then(|config| config.labels.as_ref())
        .is_some_and(|labels| labels.contains_key(LABEL_GUEST_FILTER))
}

/// Start `sidecar` if it is down. A guest sidecar's fresh namespace is open until its own script
/// loads the filter, so the agent `cname` is stopped first (which also ends a retry by Docker) and
/// this returns only once the filter is in force and refuses the host's own addresses. Docker never restarts such a sidecar by itself,
/// so no other path opens that gap.
async fn start_sidecar(docker: &Docker, sidecar: &str, cname: &str) -> Result<(), DockerError> {
    let info = docker.inspect_container(sidecar, None).await?;
    if !carries_guest_filter(&info) {
        return start_if_stopped(docker, sidecar).await;
    }
    if info.state.and_then(|state| state.running) != Some(true) {
        if container_status(docker, cname).await != ContainerStatus::NotFound {
            stop_container_with_timeout(docker, cname, CONTAINER_STOP_TIMEOUT_SECS).await?;
        }
        docker.start_container(sidecar, None).await?;
    }
    wait_for_guest_filter(docker, sidecar).await?;
    refuse_host_addresses(sidecar, &host_public_addresses()?).await
}

async fn wait_for_guest_filter(docker: &Docker, sidecar: &str) -> Result<(), DockerError> {
    let deadline =
        tokio::time::Instant::now() + std::time::Duration::from_secs(FILTER_READY_TIMEOUT_SECS);
    loop {
        let probe = run_in_sidecar(sidecar, crate::guest_net::FILTER_PROBE).await?;
        if probe.status.success() {
            return Ok(());
        }
        let status = container_status(docker, sidecar).await;
        if status != ContainerStatus::Running || tokio::time::Instant::now() >= deadline {
            return Err(DockerError::Failed(format!(
                "the guest network filter did not load: {}",
                String::from_utf8_lossy(&probe.stderr).trim()
            )));
        }
        tokio::time::sleep(std::time::Duration::from_millis(FILTER_READY_POLL_MS)).await;
    }
}

/// The id of `agent_name`'s sidecar when it exists with `layout`.
async fn current_sidecar_id(
    docker: &Docker,
    agent_name: &str,
    layout: &SidecarLayout,
) -> Option<String> {
    let info = docker
        .inspect_container(&crate::egress::sidecar_name(agent_name), None)
        .await
        .ok()?;
    let config = info.config.as_ref()?;
    let current = config.image.as_deref() == Some(layout.image.as_str())
        && config.cmd.as_ref() == Some(&layout.command);
    info.id.filter(|_| current)
}

/// Bring `agent_name`'s sidecar in line with `layout` and `proxy` and leave it running, returning
/// its id. Only a guest agent's sidecar goes without a proxy.
/// When the config changes on an already-running sidecar, `running_agent` (the agent's own
/// container name) is the one owner of the reload decision for that case: with it `Some`, the
/// agent is stopped before the sidecar reloads and started again after, so its traffic is never
/// live in the gap between the sidecar's clean shutdown (which drops its ip rules and tun0) and
/// the fresh ones coming up; `None` means no running agent rides on this sidecar right now.
async fn ensure_sidecar(
    docker: &Docker,
    env_config: &AgentEnvConfig,
    agent_name: &str,
    layout: SidecarLayout,
    proxy: Option<&crate::egress::ProxyUrl>,
    running_agent: Option<&str>,
) -> Result<String, DockerError> {
    ensure_sidecar_image(docker, env_config.guest_mode).await?;
    let config = proxy
        .map(|proxy| crate::egress::write_config(&env_config.agents_dir, agent_name, proxy))
        .transpose()
        .map_err(egress_failed)?;
    let cname = container_name(agent_name);
    if let Some(id) = current_sidecar_id(docker, agent_name, &layout).await {
        let running = container_status(docker, &id).await == ContainerStatus::Running;
        if running && config.as_ref().is_some_and(|config| config.changed) {
            let reason = &crate::lifecycle::CONTAINER_UPDATE;
            if let Some(cname) = running_agent {
                handoff_shutdown_reason(docker, agent_name, cname, reason).await;
                stop_container_with_timeout(docker, cname, CONTAINER_STOP_TIMEOUT_SECS).await?;
            }
            if let Err(e) = docker
                .restart_container(&id, None::<RestartContainerOptions>)
                .await
            {
                if running_agent.is_some() {
                    tracing::warn!(agent = %agent_name, error = %e, "failed to reload the egress sidecar; the agent was left stopped");
                }
                return Err(e.into());
            }
            if let Some(cname) = running_agent {
                handoff_boot_reason(docker, agent_name, cname, reason).await;
                if let Err(e) = start_agent(docker, agent_name, None).await {
                    tracing::warn!(agent = %agent_name, error = %e, "failed to restart the agent after an egress reload; it was left stopped");
                    return Err(e);
                }
            }
            return Ok(id);
        }
        start_sidecar(docker, &id, &cname).await?;
        return Ok(id);
    }

    let sidecar = crate::egress::sidecar_name(agent_name);
    ensure_container_removed(docker, &sidecar).await?;
    let network = ensure_agent_network(docker, agent_name).await?;
    let mut labels = HashMap::new();
    labels.insert(LABEL_USER.to_string(), crate::paths::current_user());
    labels.insert(LABEL_EGRESS_FOR.to_string(), agent_name.to_string());
    if env_config.guest_mode {
        labels.insert(LABEL_GUEST_FILTER.to_string(), "true".to_string());
    }
    let host_config = bollard::models::HostConfig {
        binds: config.as_ref().map(|config| {
            vec![format!(
                "{}:{}:ro,z",
                config.path.display(),
                crate::egress::CONFIG_MOUNT_PATH
            )]
        }),
        // The filter's shell becomes a program that ignores SIGTERM when it is PID 1.
        init: env_config.guest_mode.then_some(true),
        network_mode: Some(network),
        extra_hosts: Some(vec![host_docker_internal_mapping()]),
        dns: Some(vec![crate::egress::SIDECAR_DNS.to_string()]),
        dns_search: crate::guest_mode::dns_search(env_config.guest_mode),
        cap_add: Some(vec!["NET_ADMIN".to_string()]),
        devices: proxy.map(|_| {
            vec![bollard::models::DeviceMapping {
                path_on_host: Some(TUN_DEVICE.to_string()),
                path_in_container: Some(TUN_DEVICE.to_string()),
                cgroup_permissions: Some("rwm".to_string()),
            }]
        }),
        // Only `start_sidecar` may start a guest sidecar, so Docker gets no policy for it.
        restart_policy: (!env_config.guest_mode).then_some(bollard::models::RestartPolicy {
            name: Some(bollard::models::RestartPolicyNameEnum::ON_FAILURE),
            maximum_retry_count: Some(RESTART_MAX_RETRIES),
        }),
        ..Default::default()
    };
    let body = ContainerCreateBody {
        image: Some(layout.image),
        labels: Some(labels),
        cmd: Some(layout.command),
        host_config: Some(host_config),
        ..Default::default()
    };
    let created = docker
        .create_container(
            Some(CreateContainerOptions {
                name: Some(sidecar),
                ..Default::default()
            }),
            body,
        )
        .await?;
    start_sidecar(docker, &created.id, &cname).await?;
    Ok(created.id)
}

/// Remove `agent_name`'s sidecar and its config. Best-effort and idempotent. It must run before
/// `remove_agent_network`, because a network with an attached container cannot be removed.
async fn remove_sidecar(docker: &Docker, agents_dir: &std::path::Path, agent_name: &str) {
    if let Err(e) = ensure_container_removed(docker, &crate::egress::sidecar_name(agent_name)).await
    {
        tracing::warn!(agent = %agent_name, error = %e, "failed to remove the egress sidecar");
    }
    crate::egress::delete_config(agents_dir, agent_name);
}

/// A network mode no container carries: the expected mode of a proxied agent whose sidecar is
/// missing or on another image, so `needs_rebuild` always rebuilds it.
const SIDECAR_MISSING_NETWORK_MODE: &str = "container:<missing-egress-sidecar>";

/// The `network_mode` of an agent that joins the sidecar `sidecar_id`.
fn sidecar_network_mode(sidecar_id: &str) -> String {
    format!("{CONTAINER_NETWORK_PREFIX}{sidecar_id}")
}

/// Whether an agent's traffic goes out through a proxy. With guest mode it decides the agent's
/// network layout (`sidecar_layout`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Egress {
    Direct,
    Proxied,
}

/// The `network_mode` `create_container` would give `agent_name` for `egress`: its own network
/// when it needs no sidecar, else its current sidecar's namespace (or the missing-sidecar
/// sentinel, also when the layout cannot be told, so a doubt never reads as "no drift").
/// The one owner of that decision, shared by `expected_network_mode` (reconcile, from the stored
/// proxy) and `apply_egress_change` (an in-flight change, before it is stored).
async fn network_mode_for(
    docker: &Docker,
    env_config: &AgentEnvConfig,
    agent_name: &str,
    egress: Egress,
) -> String {
    let layout = match sidecar_layout(docker, env_config, agent_name, egress).await {
        Ok(Some(layout)) => layout,
        Ok(None) => return agent_network_name(agent_name),
        Err(e) => {
            tracing::error!(agent = %agent_name, error = %e, "cannot tell the agent's network layout");
            return SIDECAR_MISSING_NETWORK_MODE.to_string();
        }
    };
    match current_sidecar_id(docker, agent_name, &layout).await {
        Some(id) => sidecar_network_mode(&id),
        None => SIDECAR_MISSING_NETWORK_MODE.to_string(),
    }
}

/// The `network_mode` `create_container` would give `agent_name` now, from its stored proxy.
pub(crate) async fn expected_network_mode(
    docker: &Docker,
    env_config: &AgentEnvConfig,
    agent_name: &str,
) -> String {
    let egress = if crate::egress::proxy_configured(&env_config.agents_dir, agent_name) {
        Egress::Proxied
    } else {
        Egress::Direct
    };
    network_mode_for(docker, env_config, agent_name, egress).await
}

async fn ensure_sidecar_image(docker: &Docker, guest_mode: bool) -> Result<(), DockerError> {
    if guest_mode {
        ensure_guest_image(docker).await
    } else {
        ensure_egress_image(docker).await.map(|_| ())
    }
}

/// Install the sidecar's image before a recreate removes anything, so a host that cannot download
/// it keeps the agent on its old container instead of stranding it with none.
pub(crate) async fn prepare_egress(
    docker: &Docker,
    env_config: &AgentEnvConfig,
    agent_name: &str,
) -> Result<(), DockerError> {
    let proxy =
        crate::egress::load_proxy(&env_config.agents_dir, agent_name).map_err(egress_failed)?;
    if proxy.is_some() || env_config.guest_mode {
        ensure_sidecar_image(docker, env_config.guest_mode).await?;
    }
    Ok(())
}

fn started_after(later: Option<&str>, earlier: Option<&str>) -> bool {
    let parse = |stamp: Option<&str>| {
        stamp.and_then(|value| {
            time::OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339).ok()
        })
    };
    matches!((parse(later), parse(earlier)), (Some(later), Some(earlier)) if later > earlier)
}

/// False for a container between its create and its first start, which its creator owns.
fn has_started(info: &bollard::models::ContainerInspectResponse) -> bool {
    info.state
        .as_ref()
        .and_then(|state| state.started_at.as_deref())
        .is_some_and(|stamp| !stamp.is_empty() && stamp != NEVER_STARTED_AT)
}

/// True when `cname`'s sidecar restarted on its own after the agent last started (a crash that
/// Docker's `on-failure` recovered): the restart gave the sidecar a fresh namespace and left the
/// agent joined to the old, empty one. A stopped sidecar is started first, so a merely-stopped one
/// doesn't read as drifted. A stopped guest sidecar is drift by itself: starting it means stopping
/// the agent, which only `restart_into_sidecar` does.
/// A down agent needs it only as a guest that `should_run`: a restart of Docker leaves its sidecar
/// down. One that ran on this sidecar and then went down does not, so a crash stays a crash.
pub(crate) async fn egress_repair_needed(docker: &Docker, cname: &str, should_run: bool) -> bool {
    let Ok(info) = docker.inspect_container(cname, None).await else {
        return false;
    };
    let running = info.state.as_ref().and_then(|s| s.running) == Some(true);
    let left_down = should_run && isolated_from_host(&info) && has_started(&info);
    if !running && !left_down {
        return false;
    }
    let Some(sidecar_id) = network_holder_of(&info) else {
        return false;
    };
    let Ok(mut sidecar) = docker.inspect_container(&sidecar_id, None).await else {
        return false;
    };
    if sidecar.state.as_ref().and_then(|s| s.running) != Some(true) {
        if carries_guest_filter(&sidecar) {
            return true;
        }
        if let Err(e) = docker.start_container(&sidecar_id, None).await {
            tracing::warn!(container = %cname, error = %e, "failed to start the egress sidecar");
            return false;
        }
        let Ok(started) = docker.inspect_container(&sidecar_id, None).await else {
            return false;
        };
        sidecar = started;
    }
    let agent_started_at = info.state.as_ref().and_then(|s| s.started_at.as_deref());
    let sidecar_started_at = sidecar.state.as_ref().and_then(|s| s.started_at.as_deref());
    started_after(sidecar_started_at, agent_started_at)
}

/// Restart the agent so it rejoins its sidecar's fresh network namespace.
pub(crate) async fn restart_into_sidecar(docker: &Docker, agent_name: &str, cname: &str) {
    tracing::info!(agent = %agent_name, "the agent is not on its sidecar's live network; restarting it there");
    let reason = &crate::lifecycle::CONTAINER_UPDATE;
    handoff_shutdown_reason(docker, agent_name, cname, reason).await;
    handoff_boot_reason(docker, agent_name, cname, reason).await;
    if let Err(e) = stop_container_with_timeout(docker, cname, CONTAINER_RESTART_TIMEOUT_SECS).await
    {
        tracing::warn!(agent = %agent_name, error = %e, "failed to stop the agent for its sidecar");
        return;
    }
    if let Err(e) = start_container(docker, cname).await {
        tracing::warn!(agent = %agent_name, error = %e, "failed to start the agent onto its sidecar");
    }
}

#[derive(Debug)]
pub enum EgressChange {
    Set(crate::egress::ProxyUrl),
    Clear,
}

/// Store an agent's new egress choice and make it live. A URL change on a current, healthy
/// sidecar only reloads it; adding or removing the proxy, or a `Set` whose sidecar is missing or
/// on another image (so `ensure_sidecar` would otherwise tear down and replace the sidecar the
/// agent is joined to, stranding it on the dead id), changes the layout and rebuilds instead.
/// The rebuild decision compares the agent's actual `network_mode` against what `change` should
/// leave it as (`network_mode_for`), before anything is stored, so the disk guard below can run
/// before the choice is stored and a refusal changes nothing; only past it is the choice written,
/// and if applying it still fails, reconcile converges at the next boot.
pub async fn apply_egress_change(
    docker: &Docker,
    name: &str,
    env_config: &AgentEnvConfig,
    user_mounts: &[crate::mounts::HostMount],
    change: &EgressChange,
    rebuilding: &RebuildTracker,
) -> Result<(), DockerError> {
    validate_name(name)?;
    let cname = container_name(name);
    let raw = docker.inspect_container(&cname, None).await?;
    let was_running = raw.state.as_ref().and_then(|s| s.running) == Some(true);
    let agents_dir = &env_config.agents_dir;
    let actual = raw
        .host_config
        .as_ref()
        .and_then(|h| h.network_mode.as_deref())
        .unwrap_or("");
    let egress = match change {
        EgressChange::Set(_) => Egress::Proxied,
        EgressChange::Clear => Egress::Direct,
    };
    let expected = network_mode_for(docker, env_config, name, egress).await;
    let needs_rebuild = actual != expected;
    if needs_rebuild {
        let room = rebuild_room(docker, name).await;
        if room.is_too_small() {
            return Err(DockerError::Failed(format!(
                "cannot apply the proxy change for '{name}': {room}; free space and retry"
            )));
        }
    }
    match change {
        EgressChange::Set(proxy) => {
            crate::egress::save_proxy(agents_dir, name, proxy).map_err(egress_failed)?;
        }
        EgressChange::Clear => crate::egress::delete_proxy(agents_dir, name),
    }
    if !needs_rebuild {
        if let EgressChange::Set(proxy) = change {
            if let Some(layout) = sidecar_layout(docker, env_config, name, egress).await? {
                ensure_sidecar(
                    docker,
                    env_config,
                    name,
                    layout,
                    Some(proxy),
                    was_running.then_some(cname.as_str()),
                )
                .await?;
            }
        }
        return Ok(());
    }
    recreate_agent(
        docker,
        name,
        env_config,
        user_mounts,
        rebuilding,
        &crate::lifecycle::CONTAINER_UPDATE,
    )
    .await
}

/// Rebuild an agent's container with `reason` handed to both ends, starting it again only if it
/// was running.
async fn recreate_agent(
    docker: &Docker,
    name: &str,
    env_config: &AgentEnvConfig,
    user_mounts: &[crate::mounts::HostMount],
    rebuilding: &RebuildTracker,
    reason: &crate::lifecycle::LifecycleReason,
) -> Result<(), DockerError> {
    let cname = container_name(name);
    let was_running = container_status(docker, &cname).await == ContainerStatus::Running;
    if was_running {
        handoff_shutdown_reason(docker, name, &cname, reason).await;
    }
    Box::pin(rebuild_agent(
        docker,
        name,
        env_config,
        user_mounts,
        rebuilding,
    ))
    .await?;
    handoff_boot_reason(docker, name, &cname, reason).await;
    if was_running {
        start_agent(docker, name, None).await?;
    }
    Ok(())
}

/// A container a compaction can shrink: whether it runs, and its size across every layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompactionTarget {
    pub running: bool,
    pub root_fs_bytes: u64,
}

/// Read a container as a compaction target, `None` when its image outlives a rebuild (a base or
/// restore image stays, and its dead weight with it). The image is read before the size, whose
/// measure walks every layer.
pub async fn compaction_target(docker: &Docker, cname: &str) -> Option<CompactionTarget> {
    let raw = docker.inspect_container(cname, None).await.ok()?;
    if !is_snapshot_image(raw.config.as_ref()?.image.as_deref()?) {
        return None;
    }
    Some(CompactionTarget {
        running: raw.state.as_ref().and_then(|state| state.running) == Some(true),
        root_fs_bytes: container_size_root_fs(docker, cname).await?,
    })
}

/// Recreate an agent from its live filesystem, dropping the dead weight its image holds. Refused
/// unless the disk holds the new image beside the old one; a failed recreate starts a running agent
/// again, so optional work never leaves it stopped until the next boot.
pub async fn compact_agent(
    docker: &Docker,
    name: &str,
    env_config: &AgentEnvConfig,
    user_mounts: &[crate::mounts::HostMount],
    live_bytes: u64,
    rebuilding: &RebuildTracker,
) -> Result<(), DockerError> {
    validate_name(name)?;
    if !compaction_has_room(docker_storage_available_bytes(docker).await, live_bytes) {
        return Err(DockerError::Failed(format!(
            "cannot compact '{name}': the disk has no room for a {live_bytes}-byte image beside the current one"
        )));
    }
    recreate_or_resume(docker, name, env_config, user_mounts, rebuilding, &crate::lifecycle::DISK_COMPACTION).await
}

/// Recreate an agent, and start one that ran again when that fails.
async fn recreate_or_resume(
    docker: &Docker,
    name: &str,
    env_config: &AgentEnvConfig,
    user_mounts: &[crate::mounts::HostMount],
    rebuilding: &RebuildTracker,
    reason: &crate::lifecycle::LifecycleReason,
) -> Result<(), DockerError> {
    let was_running = container_status(docker, &container_name(name)).await == ContainerStatus::Running;
    let recreated = recreate_agent(docker, name, env_config, user_mounts, rebuilding, reason).await;
    if recreated.is_err() && was_running {
        if let Err(start_error) = start_agent(docker, name, None).await {
            tracing::error!(agent = %name, error = %start_error, "could not start the agent after a failed recreate");
        }
    }
    recreated
}

/// Rebuild an agent outside a boot: one whose container held a sign-in, so that its old image and
/// log can go, or one whose rebuild waited for room. The caller has checked the room.
pub(crate) async fn replace_container(
    docker: &Docker,
    name: &str,
    env_config: &AgentEnvConfig,
    user_mounts: &[crate::mounts::HostMount],
    rebuilding: &RebuildTracker,
) -> Result<(), DockerError> {
    crate::agent_code::ensure_agent_code(&env_config.config_dir)
        .map_err(|e| DockerError::Failed(format!("failed to ensure agent code: {e}")))?;
    recreate_or_resume(docker, name, env_config, user_mounts, rebuilding, &crate::lifecycle::CONTAINER_UPDATE).await
}

/// What the rebuild of an agent asks of the disk, `None` for a fact that cannot be read. The size is
/// the most the new image can take.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RebuildRoom {
    size: Option<u64>,
    available: Option<u64>,
}

pub(crate) async fn rebuild_room(docker: &Docker, name: &str) -> RebuildRoom {
    RebuildRoom {
        size: container_size_root_fs(docker, &container_name(name)).await,
        available: docker_storage_available_bytes(docker).await,
    }
}

impl RebuildRoom {
    /// The disk is known to hold the new image beside the old one.
    pub(crate) fn is_enough(self) -> bool {
        self.size.is_some_and(|size| compaction_has_room(self.available, size))
    }

    /// The disk is known not to. A fact that cannot be read never blocks a rebuild an agent needs.
    pub(crate) fn is_too_small(self) -> bool {
        self.available.is_some() && !compaction_has_room(self.available, self.size.unwrap_or(0))
    }

    fn refusal(self) -> DockerError {
        DockerError::Failed(self.to_string())
    }
}

impl std::fmt::Display for RebuildRoom {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let show = |bytes: Option<u64>| bytes.map_or_else(|| "an unknown size".to_string(), crate::agent_bundle::human_size);
        let needed = self.size.map(room_for);
        write!(f, "its rebuild needs {} of free disk space, and the disk has {}", show(needed), show(self.available))
    }
}

/// The free space that the import of a new image of `image_bytes` asks for.
pub(crate) fn room_for(image_bytes: u64) -> u64 {
    image_bytes.saturating_add(MIN_RECONCILE_DISK_BYTES)
}

/// A rebuild that a change of guest mode asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ModeRebuild {
    pub(crate) name: String,
    /// The most the new image can take.
    pub(crate) size: u64,
    /// What the old image keeps after the rebuild. Only an image of a rebuild goes with it.
    pub(crate) stays: u64,
}

/// The agents whose container does not fit `guest_mode`.
pub(crate) async fn rebuilds_for_mode(
    docker: &Docker,
    agents_dir: &std::path::Path,
    guest_mode: bool,
) -> Result<Vec<ModeRebuild>, DockerError> {
    let mut rebuilds = Vec::new();
    for name in env_file_names(agents_dir) {
        let cname = container_name(&name);
        let info = match docker.inspect_container(&cname, None).await.map_err(DockerError::from) {
            Ok(info) => info,
            Err(DockerError::NotFound(_)) => continue,
            Err(e) => return Err(e),
        };
        if fits_mode(&info, guest_mode) {
            continue;
        }
        let sized = docker.inspect_container(&cname, Some(InspectContainerOptions { size: true })).await?;
        let bytes = |size: Option<i64>| size.and_then(|size| u64::try_from(size).ok());
        let Some(size) = bytes(sized.size_root_fs) else {
            return Err(DockerError::Failed(format!("docker does not tell the size of '{name}'")));
        };
        let image = info.config.and_then(|config| config.image).unwrap_or_default();
        let stays = if is_snapshot_image(&image) { 0 } else { size.saturating_sub(bytes(sized.size_rw).unwrap_or(0)) };
        rebuilds.push(ModeRebuild { name, size, stays });
    }
    Ok(rebuilds)
}

/// Whether a container was made for `guest_mode`.
fn fits_mode(info: &bollard::models::ContainerInspectResponse, guest_mode: bool) -> bool {
    if guest_mode {
        isolated_from_host(info)
    } else {
        holds_fuse_capability(info)
    }
}

/// What the watch over the agents (`claude_guard.rs`) must know of a container.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Found {
    pub(crate) running: bool,
    /// Made a moment ago and never started, so what made it (an import, for example) is not done.
    pub(crate) in_the_making: bool,
}

/// The container of an agent, `None` when it has none.
pub(crate) async fn find_container(docker: &Docker, name: &str) -> Result<Option<Found>, DockerError> {
    let info = match docker.inspect_container(&container_name(name), None).await.map_err(DockerError::from) {
        Ok(info) => info,
        Err(DockerError::NotFound(_)) => return Ok(None),
        Err(e) => return Err(e),
    };
    let is_recent = info
        .created
        .as_deref()
        .and_then(|stamp| time::OffsetDateTime::parse(stamp, &time::format_description::well_known::Rfc3339).ok())
        .is_some_and(|created| time::OffsetDateTime::now_utc() - created < CONTAINER_MAKING_TIME);
    Ok(Some(Found {
        running: info.state.as_ref().and_then(|state| state.running) == Some(true),
        in_the_making: is_recent && !has_started(&info),
    }))
}

/// Whether the disk can take a compaction's new image with the reconcile floor to spare. Unknown
/// free space refuses: a compaction is optional work, never worth an import that fills the disk.
pub(crate) fn compaction_has_room(available: Option<u64>, live_bytes: u64) -> bool {
    available.is_some_and(|bytes| bytes >= room_for(live_bytes))
}

// --- Snapshot ---

const SNAPSHOT_TIMEOUT_SECS: u64 = 7200; // 2 hours — 25GB+ containers can take a long time
const IMPORT_PIPELINE_MAX_ATTEMPTS: u32 = 3;
const IMPORT_PIPELINE_RETRY_DELAY_SECS: u64 = 3;

/// Retry a self-contained `docker import` pipeline (`docker export | docker import`
/// or `restic dump | docker import`). These occasionally fail mid-stream with a
/// transient daemon error such as "unexpected EOF"; each attempt rebuilds the
/// image from scratch, so retrying is safe. Runs inside `spawn_blocking`, so the
/// blocking sleep between attempts is fine.
pub(crate) fn retry_import_pipeline<F>(label: &str, mut attempt: F) -> Result<(), DockerError>
where
    F: FnMut() -> Result<(), DockerError>,
{
    let mut tries = 0;
    loop {
        tries += 1;
        match attempt() {
            Ok(()) => return Ok(()),
            Err(e) if tries < IMPORT_PIPELINE_MAX_ATTEMPTS => {
                tracing::warn!(
                    "{label} attempt {tries}/{IMPORT_PIPELINE_MAX_ATTEMPTS} failed, retrying in {IMPORT_PIPELINE_RETRY_DELAY_SECS}s: {e}"
                );
                std::thread::sleep(std::time::Duration::from_secs(
                    IMPORT_PIPELINE_RETRY_DELAY_SECS,
                ));
            }
            Err(e) => return Err(e),
        }
    }
}

/// Snapshot a container's filesystem as a new image using `docker export | docker import`.
/// Unlike `docker commit`, this doesn't depend on parent image layers existing.
/// Optional `changes` apply Dockerfile instructions (e.g. LABEL) to the imported image.
pub async fn snapshot_container(
    _docker: &Docker,
    cname: &str,
    tag: &str,
    changes: &[&str],
) -> Result<(), DockerError> {
    let cname = cname.to_string();
    let tag = tag.to_string();
    let changes: Vec<String> = changes.iter().map(std::string::ToString::to_string).collect();

    tokio::time::timeout(
        std::time::Duration::from_secs(SNAPSHOT_TIMEOUT_SECS),
        tokio::task::spawn_blocking(move || {
            retry_import_pipeline("docker snapshot", || {
                let mut export_child = std::process::Command::new("docker")
                    .args(["export", &cname])
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .spawn()
                    .map_err(|e| {
                        DockerError::Failed(format!("failed to start docker export: {e}"))
                    })?;

                let export_stdout = export_child.stdout.take().ok_or_else(|| {
                    DockerError::Failed("docker export stdout not available".into())
                })?;

                let mut import_args = vec!["import".to_string()];
                for change in &changes {
                    import_args.push("--change".to_string());
                    import_args.push(change.clone());
                }
                import_args.push("-".to_string());
                import_args.push(tag.clone());

                let import_output = std::process::Command::new("docker")
                    .args(&import_args)
                    .stdin(export_stdout)
                    .output()
                    .map_err(|e| {
                        DockerError::Failed(format!("failed to run docker import: {e}"))
                    })?;

                let export_output = export_child
                    .wait_with_output()
                    .map_err(|e| DockerError::Failed(format!("docker export wait failed: {e}")))?;
                if !export_output.status.success() {
                    let stderr = String::from_utf8_lossy(&export_output.stderr);
                    return Err(DockerError::Failed(format!(
                        "docker export failed: {stderr}"
                    )));
                }
                finish_import_output(&import_output)
            })
        }),
    )
    .await
    .map_err(|_| DockerError::Failed(format!("snapshot timed out after {SNAPSHOT_TIMEOUT_SECS}s")))?
    .map_err(|e| DockerError::Failed(format!("snapshot task failed: {e}")))?
}

/// Stream `docker export <cname>` (a flat filesystem tar) straight to a file, removing the
/// partial file on failure. The caller owns the container's lifecycle: export reads a running
/// container without stopping it.
pub async fn export_container_to_file(
    cname: &str,
    output: &std::path::Path,
) -> Result<(), DockerError> {
    let cname = cname.to_string();
    let output_path = output.to_path_buf();

    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(SNAPSHOT_TIMEOUT_SECS),
        tokio::task::spawn_blocking(move || -> Result<(), DockerError> {
            let file = std::fs::File::create(&output_path)
                .map_err(|e| DockerError::Failed(format!("failed to create export file: {e}")))?;
            let out = std::process::Command::new("docker")
                .args(["export", &cname])
                .stdout(std::process::Stdio::from(file))
                .stderr(std::process::Stdio::piped())
                .output()
                .map_err(|e| DockerError::Failed(format!("failed to run docker export: {e}")))?;
            if out.status.success() {
                return Ok(());
            }
            let stderr = String::from_utf8_lossy(&out.stderr);
            Err(DockerError::Failed(format!(
                "docker export failed: {stderr}"
            )))
        }),
    )
    .await;

    let result = match outcome {
        Ok(Ok(exported)) => exported,
        Ok(Err(join_error)) => Err(DockerError::Failed(format!(
            "export task failed: {join_error}"
        ))),
        Err(_) => Err(DockerError::Failed(format!(
            "export timed out after {SNAPSHOT_TIMEOUT_SECS}s"
        ))),
    };
    if result.is_err() {
        tokio::fs::remove_file(output).await.ok();
    }
    result
}

/// The `docker import - <image_ref>` command a caller feeds a flat filesystem tar into.
/// Stdin is piped so the reader owns the stream; `finish_import_output` reads the result.
pub fn import_container_fs_tar_cmd(image_ref: &str) -> std::process::Command {
    let mut cmd = std::process::Command::new("docker");
    cmd.args(["import", "-", image_ref])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    cmd
}

/// Map a finished `import_container_fs_tar_cmd` run to a result, naming docker's stderr.
pub fn finish_import_output(output: &std::process::Output) -> Result<(), DockerError> {
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    Err(DockerError::Failed(format!(
        "docker import failed: {stderr}"
    )))
}

// --- Container creation ---

/// Assemble the full bind list for a container: base mounts (env, constitution, upstream,
/// optional core) plus user-granted host mounts.
fn assemble_binds(
    env_mount: String,
    constitution_mount: String,
    upstream_mount: String,
    core_mount: String,
    user_mounts: &[crate::mounts::HostMount],
) -> Vec<String> {
    let mut binds = vec![env_mount, constitution_mount, upstream_mount, core_mount];
    for m in user_mounts {
        binds.push(crate::mounts::bind_string(m));
    }
    binds
}

/// What identifies one container to create, beyond the daemon-wide docker handle
/// and env config: its names, image, port, and per-agent mount choices.
pub struct ContainerSpec<'a> {
    pub cname: &'a str,
    pub image: &'a str,
    pub port: u16,
    pub agent_name: &'a str,
    pub user_mounts: &'a [crate::mounts::HostMount],
}

/// The memory limit of a guest agent, `None` when Docker does not tell the host's memory.
async fn guest_memory_limit(docker: &Docker) -> Option<i64> {
    let limit = docker.info().await.ok().and_then(|info| info.mem_total).and_then(guest_memory_share);
    if limit.is_none() {
        tracing::warn!("docker does not tell the memory of this host, so the agent gets no memory limit");
    }
    limit
}

fn guest_memory_share(host_bytes: i64) -> Option<i64> {
    Some(host_bytes / 4 * GUEST_MEMORY_QUARTERS).filter(|limit| *limit > 0)
}

pub async fn create_container(
    docker: &Docker,
    env_config: &AgentEnvConfig,
    spec: ContainerSpec<'_>,
) -> Result<(), DockerError> {
    let ContainerSpec {
        cname,
        image,
        port,
        agent_name,
        user_mounts,
    } = spec;
    let network_name = ensure_agent_network(docker, agent_name).await?;
    let proxy =
        crate::egress::load_proxy(&env_config.agents_dir, agent_name).map_err(egress_failed)?;
    let egress = if proxy.is_some() {
        Egress::Proxied
    } else {
        Egress::Direct
    };
    // A container in a sidecar's namespace takes its hosts and DNS from the sidecar.
    let (network_mode, extra_hosts) =
        if let Some(layout) = sidecar_layout(docker, env_config, agent_name, egress).await? {
            // No running agent container rides on this sidecar yet: it's being (re)created fresh.
            let sidecar_id =
                ensure_sidecar(docker, env_config, agent_name, layout, proxy.as_ref(), None).await?;
            (sidecar_network_mode(&sidecar_id), None)
        } else {
            remove_sidecar(docker, &env_config.agents_dir, agent_name).await;
            (network_name, Some(vec![host_docker_internal_mapping()]))
        };
    let agent_token = generate_agent_token();
    let is_new_agent = !env_config.agents_dir.join(format!("{agent_name}.env")).exists();
    let env_path = write_agent_env_file(env_config, agent_name, port, &agent_token)?;
    let env_mount = format!("{}:{}:ro,z", env_path.display(), ENV_MOUNT_DEST);

    let constitution_path = ensure_constitution_file(&env_config.agents_dir, agent_name)?;
    let constitution_mount = format!(
        "{}:{}:ro,z",
        constitution_path.display(),
        CONSTITUTION_MOUNT_DEST
    );

    let code_dir = crate::agent_code::agent_code_dir(&env_config.config_dir);
    let core_mount = format!(
        "{}:{}:ro,z",
        code_dir.join("core").display(),
        CORE_MOUNT_DEST
    );

    let upstream_mount = format!(
        "{}:{}:ro,z",
        crate::upstream::upstream_dir(&env_config.config_dir).display(),
        UPSTREAM_MOUNT_DEST
    );

    let mut labels = HashMap::new();
    labels.insert(LABEL_MANAGED.to_string(), "true".to_string());
    labels.insert(LABEL_USER.to_string(), crate::paths::current_user());
    labels.insert(LABEL_AGENT_NAME.to_string(), agent_name.to_string());

    let binds = assemble_binds(
        env_mount,
        constitution_mount,
        upstream_mount,
        core_mount,
        user_mounts,
    );

    let mut device_requests = None;
    match gpu_available(docker).await {
        GpuStatus::Ready => {
            device_requests = Some(vec![bollard::models::DeviceRequest {
                count: Some(-1),
                capabilities: Some(vec![vec![GPU_CAPABILITY.to_string()]]),
                ..Default::default()
            }]);
            tracing::info!("GPU detected, enabling passthrough");
        }
        GpuStatus::NoRuntime => {
            tracing::warn!("NVIDIA GPU detected but nvidia-container-toolkit is not installed. Install it to enable GPU passthrough: https://docs.nvidia.com/datacenter/cloud-native/container-toolkit/latest/install-guide.html");
        }
        GpuStatus::NoGpu => {}
    }

    let memory = if env_config.guest_mode { guest_memory_limit(docker).await } else { None };

    tracing::info!(agent = %agent_name, image = %image, "creating container");

    let host_config = bollard::models::HostConfig {
        binds: Some(binds),
        network_mode: Some(network_mode),
        extra_hosts,
        // core.main launches detached skill daemons and is not an init system. Without Docker's
        // tiny init as PID 1, an exited daemon is reparented to core.main and remains a zombie
        // indefinitely because nothing reaps it.
        init: Some(true),
        restart_policy: Some(bollard::models::RestartPolicy {
            name: Some(bollard::models::RestartPolicyNameEnum::ON_FAILURE),
            maximum_retry_count: Some(RESTART_MAX_RETRIES),
        }),
        device_requests,
        devices: Some(vec![bollard::models::DeviceMapping {
            path_on_host: Some("/dev/fuse".to_string()),
            path_in_container: Some("/dev/fuse".to_string()),
            cgroup_permissions: Some("rwm".to_string()),
        }]),
        cap_add: (!env_config.guest_mode).then(|| vec![FUSE_CAPABILITY.to_string()]),
        cap_drop: env_config
            .guest_mode
            .then(|| vec![GUEST_DROPPED_CAPABILITY.to_string()]),
        pids_limit: env_config.guest_mode.then_some(GUEST_PIDS_LIMIT),
        memory,
        ..Default::default()
    };

    let config = ContainerCreateBody {
        image: Some(image.to_string()),
        tty: Some(true),
        labels: Some(labels),
        cmd: Some(agent_container_cmd()),
        working_dir: Some("/root".to_string()),
        host_config: Some(host_config),
        ..Default::default()
    };

    let create_opts = CreateContainerOptions {
        name: Some(cname.to_string()),
        ..Default::default()
    };

    match docker.create_container(Some(create_opts), config).await {
        Ok(_) => Ok(()),
        Err(e) => {
            // Without the file of an agent in a rebuild, its snapshot reads as one of a deleted agent.
            if is_new_agent {
                delete_agent_env_file(&env_config.agents_dir, agent_name);
            }
            Err(DockerError::from(e))
        }
    }
}

// --- Lifecycle-reason inboxes ---

/// One-shot inbox the agent drains on its next boot (agent `state_store.take_pending_reason`).
/// The JSON payload keeps operational log copy separate from the authenticated agent message.
/// New agents also accept the legacy plain string during rolling upgrades.
pub(crate) const PENDING_RESTART_REASON_PATH: &str = "/root/agent/data/pending_restart_reason";

/// One-shot inbox the running agent drains when it receives SIGTERM. It is separate from the
/// restart inbox because backup/rebuild writes this before stopping the container, while the boot
/// reason must be written after snapshotting so a restore cannot replay a stale greeting.
pub(crate) const PENDING_SHUTDOWN_REASON_PATH: &str = "/root/agent/data/pending_shutdown_reason";

/// Best-effort handoff to the running process immediately before vestad sends SIGTERM. Only the
/// operational copy is written: the dying process logs it and nothing else reads it.
pub(crate) async fn handoff_shutdown_reason(
    docker: &Docker,
    name: &str,
    cname: &str,
    reason: &crate::lifecycle::LifecycleReason,
) {
    if let Err(err) =
        docker_cp_content(docker, cname, &reason.log_reason, PENDING_SHUTDOWN_REASON_PATH).await
    {
        tracing::warn!(agent = %name, error = %err, "failed to write shutdown reason");
    }
}

/// Best-effort handoff to the process that will start from this container: a failed write only
/// costs a missing greeting line, never the restart itself.
pub(crate) async fn handoff_boot_reason(
    docker: &Docker,
    name: &str,
    cname: &str,
    reason: &crate::lifecycle::LifecycleReason,
) {
    match serde_json::to_string(reason) {
        Ok(payload) => {
            if let Err(err) =
                docker_cp_content(docker, cname, &payload, PENDING_RESTART_REASON_PATH).await
            {
                tracing::warn!(agent = %name, error = %err, "failed to write restart reason");
            }
        }
        Err(error) => {
            tracing::warn!(agent = %name, %error, "failed to serialize restart reason");
        }
    }
}

// --- Credential injection ---

pub(crate) async fn docker_cp_content(
    docker: &Docker,
    container: &str,
    content: &str,
    dest: &str,
) -> Result<(), DockerError> {
    // dest is a full path like "/root/.claude.json" — split into dir and filename
    let path = std::path::Path::new(dest);
    let parent = path.parent().and_then(|p| p.to_str()).unwrap_or("/");
    let file_name = path.file_name().and_then(|f| f.to_str()).unwrap_or("file");
    upload_to_container(docker, container, parent, file_name, content.as_bytes()).await
}

/// Coarse, user-facing stage of first-time agent creation, emitted in order so the
/// onboarding UI can show honest status instead of a decorative loop. The dominant
/// wait is the image step (`Pulling` on a release, `Building` from a local checkout).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BuildPhase {
    Pulling,
    Building,
    Preparing,
    Creating,
    Starting,
}

/// A long-running operation vestad runs against an agent that already exists. Distinct from
/// `AgentStatus`, which describes the container: a backup snapshots a live agent and a restore
/// replaces it, so neither is visible in the container state a client can otherwise read. Both
/// outlive the request that started them, so without carrying them on the roster every client
/// except the initiator sees an idle agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentOperation {
    BackingUp,
    Restoring,
    /// A planned stop/start cycle vestad performs (a user restart, an agent self-restart such
    /// as the nightly dream). Internal only: it exists to mark the cycle as planned work for
    /// the lifecycle push, and `on_wire` keeps it off the roster shipped clients parse.
    Restarting,
    /// A user stop in flight. The agent process exits (its tap drops) before Docker reports the
    /// container stopped, a window the container reading alone would project as `Starting`.
    /// Internal only, like `Restarting`: the roster projects `Stopped` for its duration.
    Stopping,
}

impl AgentOperation {
    /// Whether shipped clients know this operation; the roster projects only these.
    pub fn on_wire(self) -> bool {
        matches!(self, AgentOperation::BackingUp | AgentOperation::Restoring)
    }
}

/// A cheap, clonable sink for `BuildPhase` updates. The create handler wires one
/// that records into shared state, which the roster (and the replica tree) carries.
#[derive(Clone)]
pub struct BuildProgress {
    sink: std::sync::Arc<dyn Fn(BuildPhase) + Send + Sync>,
}

impl BuildProgress {
    pub fn new(sink: std::sync::Arc<dyn Fn(BuildPhase) + Send + Sync>) -> Self {
        Self { sink }
    }

    pub fn set(&self, phase: BuildPhase) {
        (self.sink)(phase);
    }
}

impl std::fmt::Debug for BuildProgress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BuildProgress").finish_non_exhaustive()
    }
}

pub async fn create_agent(
    docker: &Docker,
    name: &str,
    env_config: &AgentEnvConfig,
    progress: &BuildProgress,
) -> Result<String, DockerError> {
    let name = if name == "ignisinextinctus" {
        "vesta"
    } else {
        name
    };
    validate_name(name)?;
    if name != "vesta" && name.contains("vesta") {
        return Err(DockerError::InvalidName(
            "agent name must not contain 'vesta'".into(),
        ));
    }
    let cname = container_name(name);

    if container_status(docker, &cname).await != ContainerStatus::NotFound {
        return Err(DockerError::AlreadyExists(format!(
            "agent '{name}' already exists"
        )));
    }

    let image = resolve_image(docker, progress).await?;

    progress.set(BuildPhase::Preparing);
    tracing::info!(agent = %name, "ensuring agent code");
    crate::agent_code::ensure_agent_code(&env_config.config_dir)
        .map_err(|e| DockerError::Failed(format!("agent code: {e}")))?;

    progress.set(BuildPhase::Creating);
    let port = allocate_port()?;
    create_container(
        docker,
        env_config,
        ContainerSpec {
            cname: &cname,
            image: &image,
            port,
            agent_name: name,
            user_mounts: &[],
        },
    )
    .await?;

    Ok(name.to_string())
}

/// `reason` is `None` when the boot inbox is already written (a rebuild/rename wrote it into the
/// new container) or when there is no prior process to explain the boot to (a fresh agent).
pub async fn start_agent(
    docker: &Docker,
    name: &str,
    reason: Option<&crate::lifecycle::LifecycleReason>,
) -> Result<(), DockerError> {
    validate_name(name)?;
    let cname = container_name(name);
    if guard_alive(container_status(docker, &cname).await, name)? == ContainerStatus::Running {
        return Ok(());
    }
    if let Some(reason) = reason {
        handoff_boot_reason(docker, name, &cname, reason).await;
    }
    start_container(docker, &cname).await.map_err(|e| DockerError::Failed(format!("failed to start '{name}': {e}")))
}

#[derive(Serialize)]
pub struct StartAllResult {
    pub name: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

pub async fn start_all_agents(docker: &Docker) -> Vec<StartAllResult> {
    let mut results = Vec::new();
    for ManagedAgent { cname, agent_name } in list_managed_agents(docker).await {
        let running = container_status(docker, &cname).await == ContainerStatus::Running;
        if !running {
            handoff_boot_reason(docker, &agent_name, &cname, &crate::lifecycle::START_ALL).await;
        }
        let started = if running { Ok(()) } else { start_container(docker, &cname).await };
        let error = started.err().map(|e| format!("failed to start: {e}"));
        results.push(StartAllResult {
            name: agent_name,
            ok: error.is_none(),
            error,
        });
    }
    results
}

pub async fn stop_agent(docker: &Docker, name: &str) -> Result<(), DockerError> {
    validate_name(name)?;
    let cname = container_name(name);
    if guard_alive(container_status(docker, &cname).await, name)? == ContainerStatus::Stopped {
        return Ok(());
    }
    handoff_shutdown_reason(docker, name, &cname, &crate::lifecycle::MANUAL_STOP).await;
    stop_container_with_timeout(docker, &cname, CONTAINER_STOP_TIMEOUT_SECS).await?;
    Ok(())
}

/// Stop every running managed agent (best-effort, graceful). Called on vestad's own shutdown so a
/// vestad update/restart never leaves an agent running on a soon-to-be-stale container: the next
/// vestad boot rebuilds-then-starts the desired-running ones. The graceful stop (SIGTERM, then the
/// stop timeout) lets each agent flush its SQLite/state before exit. Desired-state is untouched —
/// these agents come back on the next boot unless the user marked them stopped.
pub async fn stop_all_agents(docker: &Docker) {
    for ManagedAgent { cname, agent_name } in list_managed_agents(docker).await {
        if container_status(docker, &cname).await == ContainerStatus::Running {
            tracing::info!(agent = %agent_name, "stopping for vestad shutdown");
            handoff_shutdown_reason(
                docker,
                &agent_name,
                &cname,
                &crate::lifecycle::VESTAD_SHUTDOWN,
            )
            .await;
            handoff_boot_reason(
                docker,
                &agent_name,
                &cname,
                &crate::lifecycle::VESTAD_RESUME,
            )
            .await;
            stop_container_with_timeout(docker, &cname, CONTAINER_STOP_TIMEOUT_SECS)
                .await
                .ok();
        }
    }
}

/// A caller reason counts only when it carries copy; a blank one is the same as none.
fn stated_reason(
    reason: Option<crate::lifecycle::LifecycleReason>,
) -> Option<crate::lifecycle::LifecycleReason> {
    reason.filter(|reason| !reason.log_reason.trim().is_empty())
}

fn restart_reason_or_default(
    reason: Option<crate::lifecycle::LifecycleReason>,
) -> crate::lifecycle::LifecycleReason {
    stated_reason(reason).unwrap_or_else(|| crate::lifecycle::DEFAULT_RESTART.clone())
}

fn restart_reason_for_mount_change(
    reason: Option<crate::lifecycle::LifecycleReason>,
    actual_mounts: &[(String, String, bool)],
    desired_mounts: &[crate::mounts::HostMount],
) -> crate::lifecycle::LifecycleReason {
    // A caller with something specific to say wins; otherwise the mount delta vestad can derive is
    // more informative than the generic manual reason, so it speaks.
    stated_reason(reason)
        .or_else(|| crate::mounts::mount_change_reason(actual_mounts, desired_mounts))
        .unwrap_or_else(|| crate::lifecycle::DEFAULT_RESTART.clone())
}

pub async fn restart_agent(
    docker: &Docker,
    name: &str,
    env_config: &AgentEnvConfig,
    user_mounts: &[crate::mounts::HostMount],
    reason: Option<crate::lifecycle::LifecycleReason>,
    rebuilding: &RebuildTracker,
) -> Result<(), DockerError> {
    validate_name(name)?;
    let cname = container_name(name);
    ensure_exists(docker, &cname).await?;

    // A grant change can't be applied by a plain restart (binds are fixed at creation), so if the
    // desired mounts drifted from the container, recreate; otherwise a cheap restart.
    if let Ok(raw) = docker.inspect_container(&cname, None).await {
        // Scope the recreate to what a plain restart cannot survive or apply: a changed grant (binds
        // are fixed at creation) and a GPU request the host can no longer serve (the start half of
        // the restart would fail and leave the agent down), and a container guest mode bars from
        // starting. Any other drift is reconcile's job: a
        // rebuild on every restart would mint a new agent token mid-session.
        let actual_mounts = actual_user_mounts(&raw);
        let mounts_drifted = user_mounts_drifted(&actual_mounts, user_mounts);
        let gpu_lost = requests_gpu(&raw) && !gpu_passthrough_ready(docker).await;
        let unisolated = env_config.guest_mode && !isolated_from_host(&raw);
        if mounts_drifted || gpu_lost || unisolated {
            // A recreate snapshots the container; skip it when the disk has no room (a mid-snapshot
            // failure corrupts the writable layer). The recreate IS the point of this restart, and
            // reconcile also defers such a rebuild, so surface a truthful error and leave the
            // agent running as it is.
            let room = rebuild_room(docker, name).await;
            if room.is_too_small() {
                let blocked = if mounts_drifted {
                    "apply host-folder grants for"
                } else if gpu_lost {
                    "restart without the unavailable GPU"
                } else {
                    "isolate"
                };
                tracing::error!(agent = %name, mounts_drifted, gpu_lost, "restart needs a recreate but the disk has no room");
                return Err(DockerError::Failed(format!(
                    "cannot {blocked} '{name}': {room}; free space and retry"
                )));
            }
            tracing::info!(agent = %name, mounts_drifted, gpu_lost, "restart: recreating");
            let effective = restart_reason_for_mount_change(reason, &actual_mounts, user_mounts);
            handoff_shutdown_reason(docker, name, &cname, &effective).await;
            rebuild_agent(docker, name, env_config, user_mounts, rebuilding).await?;
            // Written into the freshly created container AFTER the rebuild: a write before it
            // would survive a failed rebuild in the old container, claiming access that was
            // never applied (and would bake the reason into the rebuild snapshot).
            handoff_boot_reason(docker, name, &cname, &effective).await;
            return start_agent(docker, name, None).await;
        }
    } else {
        tracing::warn!(agent = %name, "restart: container inspect failed; doing a plain restart (mount changes apply on next reconcile)");
    }
    // The container's filesystem survives a plain restart, so the inbox written here is read on the
    // very next boot.
    let effective = restart_reason_or_default(reason);
    handoff_shutdown_reason(docker, name, &cname, &effective).await;
    handoff_boot_reason(docker, name, &cname, &effective).await;
    docker
        .restart_container(
            &cname,
            Some(RestartContainerOptions {
                t: Some(CONTAINER_RESTART_TIMEOUT_SECS),
                signal: None,
            }),
        )
        .await?;
    Ok(())
}

/// Free space (in bytes) on the filesystem backing `path`, or `None` if it can't be read.
fn available_disk_bytes(path: &std::path::Path) -> Option<u64> {
    let stat = nix::sys::statvfs::statvfs(path).ok()?;
    Some(stat.blocks_available() * stat.fragment_size())
}

/// Free space on Docker's storage filesystem (where container writable layers live), or
/// `None` if Docker doesn't report a root dir or it can't be stat'd. We probe Docker's
/// actual data-root rather than assuming `/` so the guard is accurate when Docker stores
/// containers on a separate volume.
pub(crate) async fn docker_storage_available_bytes(docker: &Docker) -> Option<u64> {
    let root = docker.info().await.ok()?.docker_root_dir?;
    available_disk_bytes(std::path::Path::new(&root))
}

/// Ensure all containers match expected config and running agents are restarted.
/// Called once at startup after agent code and env files are ready.
/// `agent_code_changed` is true when this boot re-extracted the embedded core (see
/// `agent_code_is_stale`); running agents are restarted to reload it.
/// Returns the agents that did not get where they belong, each with the reason. The caller tries
/// them again.
pub async fn reconcile_containers(
    docker: &Docker,
    env_config: &AgentEnvConfig,
    agent_code_changed: bool,
    wants_running: &(dyn Fn(&str) -> bool + Send + Sync),
    mounts_for: &(dyn Fn(&str) -> Vec<crate::mounts::HostMount> + Send + Sync),
    rebuilding: &RebuildTracker,
) -> BTreeMap<String, String> {
    // Before listing containers: an agent whose rebuild died after its old container was removed
    // has none, so it would be invisible to every phase below.
    let mut outstanding = resume_interrupted_rebuilds(docker, env_config, mounts_for).await;

    let agents = list_managed_agents(docker).await;
    if agents.is_empty() {
        return outstanding;
    }

    // Phase 1: ensure env files exist
    for ManagedAgent {
        cname,
        agent_name: name,
    } in &agents
    {
        let env_path = env_config.agents_dir.join(format!("{name}.env"));
        if env_path.is_file() {
            tracing::info!(agent = %name, "env file ok");
        } else {
            if env_path.exists() {
                tracing::warn!(agent = %name, path = %env_path.display(), "env path is not a file, removing");
                if let Err(e) = std::fs::remove_dir_all(&env_path) {
                    tracing::error!(agent = %name, error = %e, "failed to remove stale env path");
                    continue;
                }
            }
            tracing::info!(agent = %name, "env file missing, recreating");
            let port = read_container_env(docker, cname, "WS_PORT")
                .await
                .and_then(|v| v.parse::<u16>().ok())
                .or_else(|| allocate_port().ok());
            if let Some(port) = port {
                let token = generate_agent_token();
                if let Err(e) = write_agent_env_file(env_config, name, port, &token) {
                    tracing::error!(agent = %name, error = %e, "failed to create env file");
                }
            } else {
                tracing::error!(agent = %name, "could not determine or allocate port for env file");
            }
        }
    }

    // Phase 2: find the containers with wrong config. The whole batch is determined and marked as
    // rebuilding up front: rebuilds run serially and take minutes each, so agents waiting their
    // turn must already report `Rebuilding`, not `Stopped`.
    let gpu_ready = gpu_passthrough_ready(docker).await;
    let mut pending = Vec::new();
    // Whose container lost a real credential now, so that its running process can still hold it.
    let mut unsealed = HashSet::new();
    let mut still_inside = HashSet::new();
    for ManagedAgent {
        cname,
        agent_name: name,
    } in &agents
    {
        let raw = match docker.inspect_container(cname, None).await {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(agent = %name, error = %e, "skipping reconcile: inspect failed");
                continue;
            }
        };
        let desired_mounts = mounts_for(name);
        let drifted = has_drifted(docker, env_config, name, &raw, &desired_mounts, gpu_ready).await;
        if env_config.guest_mode {
            match seal_claude_credential(docker, &env_config.agents_dir, name, cname).await {
                Ok(Seal::Removed) => {
                    unsealed.insert(name.as_str());
                }
                Ok(Seal::Unchanged) => {}
                Ok(Seal::StillInside(e)) => {
                    tracing::error!(agent = %name, error = %e, "failed to move the claude credential to the gateway");
                    still_inside.insert(name.as_str());
                }
                Err(e) => tracing::error!(agent = %name, error = %e, "could not check the container for a claude credential"),
            }
        }
        // A rebuild now would put the credential into a new image.
        let awaits_rebuild = env_config.guest_mode
            && !still_inside.contains(name.as_str())
            && container_awaits_rebuild(docker, &env_config.agents_dir, name).await.unwrap_or_else(|e| {
                tracing::warn!(agent = %name, error = %e, "could not read what still holds the claude credential");
                false
            });
        if !drifted && !awaits_rebuild {
            tracing::info!(agent = %name, "config ok, no rebuild needed");
            continue;
        }
        tracing::info!(agent = %name, "rebuild needed");
        pending.push(PendingRebuild {
            name,
            cname,
            raw,
            desired_mounts,
            mark: rebuilding.mark(name),
        });
    }

    // Phase 3: bring each agent in line with the user's desired-run state, the ones that need no
    // rebuild first and each other one right after its own, so that the agents are not all down for
    // the whole batch. An agent never starts on a container that still waits for its rebuild here.
    let boot = BootStart { docker, env_config, agent_code_changed, wants_running, unsealed, still_inside };
    for ManagedAgent { cname, agent_name } in &agents {
        if !pending.iter().any(|item| item.name == agent_name) {
            if let Err(e) = boot.settle(agent_name, cname).await {
                tracing::error!(agent = %agent_name, error = %e, "the agent is down; vestad tries again");
                outstanding.insert(agent_name.clone(), e.to_string());
            }
        }
    }
    for item in pending {
        let rebuilt = rebuild_drifted(docker, env_config, &item, rebuilding).await;
        let settled = boot.settle(item.name, item.cname).await;
        if let Err(e) = rebuilt.and(settled) {
            tracing::error!(agent = %item.name, error = %e, "the agent is not on its new container; vestad tries again");
            outstanding.insert(item.name.to_string(), e.to_string());
        }
        drop(item.mark);
    }

    // Summary: log which agents are running after reconciliation. Agents this pass left alone
    // (already running, no rebuild) have no cached bridge address yet; the cache resolves one
    // on first miss (`AgentStatusCache::bridge_ip_or_resolve`), so nothing pre-warms it here.
    let mut running = Vec::new();
    let mut stopped = Vec::new();
    for ManagedAgent {
        cname,
        agent_name: name,
    } in &agents
    {
        if container_status(docker, cname).await == ContainerStatus::Running {
            running.push(name.clone());
        } else {
            stopped.push(name.clone());
        }
    }
    if !running.is_empty() {
        tracing::info!(agents = ?running, "running");
    }
    if !stopped.is_empty() {
        tracing::info!(agents = ?stopped, "stopped");
    }
    outstanding
}

struct PendingRebuild<'a> {
    name: &'a str,
    cname: &'a str,
    raw: bollard::models::ContainerInspectResponse,
    desired_mounts: Vec<crate::mounts::HostMount>,
    /// Held until the agent has its run state, so it never dips back to `Stopped` in between.
    mark: RebuildMark,
}

async fn rebuild_drifted(
    docker: &Docker,
    env_config: &AgentEnvConfig,
    item: &PendingRebuild<'_>,
    rebuilding: &RebuildTracker,
) -> Result<(), DockerError> {
    let room = rebuild_room(docker, item.name).await;
    if room.is_too_small() {
        return Err(room.refusal());
    }
    crate::agent_code::ensure_agent_code(&env_config.config_dir)
        .map_err(|e| DockerError::Failed(format!("failed to ensure agent code: {e}")))?;
    let reason = crate::mounts::mount_change_reason(&actual_user_mounts(&item.raw), &item.desired_mounts)
        .unwrap_or_else(|| crate::lifecycle::CONTAINER_UPDATE.clone());
    handoff_shutdown_reason(docker, item.name, item.cname, &reason).await;
    rebuild_agent(docker, item.name, env_config, &item.desired_mounts, rebuilding).await?;
    tracing::info!(agent = %item.name, "rebuild complete");
    handoff_boot_reason(docker, item.name, item.cname, &reason).await;
    Ok(())
}

/// What decides whether an agent runs at the end of a boot. vestad owns boot-start: `on-failure`
/// never starts a container when the Docker daemon starts.
struct BootStart<'a> {
    docker: &'a Docker,
    env_config: &'a AgentEnvConfig,
    agent_code_changed: bool,
    wants_running: &'a (dyn Fn(&str) -> bool + Send + Sync),
    /// Whose container lost a real credential in this boot.
    unsealed: HashSet<&'a str>,
    /// Whose container still holds one.
    still_inside: HashSet<&'a str>,
}

impl BootStart<'_> {
    /// Migrate the agent's policy to on-failure in place (a legacy `unless-stopped` one would let
    /// Docker start it on the next boot), then start, restart, or stop it. An error is the reason why
    /// an agent that should run does not.
    async fn settle(&self, name: &str, cname: &str) -> Result<(), DockerError> {
        let docker = self.docker;
        if let Err(e) = ensure_on_failure_policy(docker, cname).await {
            tracing::warn!(agent = %name, error = %e, "failed to set on-failure restart policy");
        }
        let raw = docker.inspect_container(cname, None).await.ok();
        let running = raw
            .as_ref()
            .and_then(|r| r.state.as_ref())
            .and_then(|s| s.running)
            .unwrap_or(false);
        let barred = if self.env_config.guest_mode && !raw.as_ref().is_some_and(isolated_from_host) {
            Some("its container was made without the isolation of guest mode, so it waits for its rebuild")
        } else {
            self.still_inside.contains(name).then_some("its container still holds a claude sign-in, and the move to the gateway failed")
        };
        let wants_running = (self.wants_running)(name);
        if wants_running && barred.is_none() {
            if !running {
                tracing::info!(agent = %name, "starting (desired running)");
                return start_container(docker, cname).await;
            } else if self.agent_code_changed || self.unsealed.contains(name) {
                // vestad re-extracted the embedded core this boot. A running agent still holds the
                // old code in memory and its core mount points at the now-replaced dir, so restart
                // it to reload the new core and re-bind the mount. (Boot-started agents above came
                // up fresh already; this catches agents that stayed running across the upgrade.)
                tracing::info!(agent = %name, "restarting to pick up new agent code or a sealed credential");
                handoff_shutdown_reason(docker, name, cname, &crate::lifecycle::CODE_UPDATE).await;
                handoff_boot_reason(docker, name, cname, &crate::lifecycle::CODE_UPDATE).await;
                docker
                    .restart_container(
                        cname,
                        Some(RestartContainerOptions {
                            t: Some(CONTAINER_RESTART_TIMEOUT_SECS),
                            signal: None,
                        }),
                    )
                    .await?;
            }
        } else if running {
            tracing::info!(agent = %name, barred, "stopping");
            handoff_shutdown_reason(docker, name, cname, &crate::lifecycle::DESIRED_STOP).await;
            stop_container_with_timeout(docker, cname, CONTAINER_STOP_TIMEOUT_SECS)
                .await
                .ok();
        }
        match barred {
            Some(reason) if wants_running => Err(DockerError::Failed(reason.into())),
            _ => Ok(()),
        }
    }
}

/// Whether the container of an agent differs from the one `create_container` would make now.
async fn has_drifted(
    docker: &Docker,
    env_config: &AgentEnvConfig,
    name: &str,
    raw: &bollard::models::ContainerInspectResponse,
    desired_mounts: &[crate::mounts::HostMount],
    gpu_ready: bool,
) -> bool {
    let expected_network = expected_network_mode(docker, env_config, name).await;
    needs_rebuild(&container_name(name), &expected_network, raw, desired_mounts, gpu_ready)
        || holds_fuse_capability(raw) == env_config.guest_mode
}

/// The same for an agent whose rebuild did not happen at the boot, `None` once it has no container.
pub(crate) async fn still_drifted(
    docker: &Docker,
    env_config: &AgentEnvConfig,
    name: &str,
    desired_mounts: &[crate::mounts::HostMount],
) -> Result<Option<bool>, DockerError> {
    let raw = match docker.inspect_container(&container_name(name), None).await.map_err(DockerError::from) {
        Ok(raw) => raw,
        Err(DockerError::NotFound(_)) => return Ok(None),
        Err(e) => return Err(e),
    };
    let gpu_ready = gpu_passthrough_ready(docker).await;
    Ok(Some(has_drifted(docker, env_config, name, &raw, desired_mounts, gpu_ready).await))
}

pub async fn destroy_agent(
    docker: &Docker,
    name: &str,
    agents_dir: &std::path::Path,
) -> Result<(), DockerError> {
    validate_name(name)?;
    let cname = container_name(name);
    if find_container(docker, name).await?.is_some() {
        if guard_alive(container_status(docker, &cname).await, name)? == ContainerStatus::Running {
            handoff_shutdown_reason(docker, name, &cname, &crate::lifecycle::DESTROY).await;
            stop_container_with_timeout(docker, &cname, CONTAINER_STOP_TIMEOUT_SECS)
                .await
                .ok();
        }
        remove_container_force(docker, &cname).await?;
    } else if env_file_names(agents_dir).iter().any(|known| known == name) {
        // A rebuild or a restore that failed halfway left the agent without a container.
        let snapshots = rebuild_snapshots_by_agent(docker).await.remove(name).unwrap_or_default();
        remove_snapshots(docker, snapshots.iter().map(|(_, tag)| tag.as_str())).await;
    } else {
        return Err(DockerError::NotFound(format!("agent '{name}' not found")));
    }
    remove_sidecar(docker, agents_dir, name).await;
    crate::egress::delete_proxy(agents_dir, name);
    if let Err(e) = crate::claude_credential::store(agents_dir, name, &crate::claude_credential::Held::Nothing) {
        tracing::error!(agent = %name, error = %e, "failed to delete the claude credential");
    }
    remove_agent_network(docker, name).await;
    if let Err(e) = crate::claude_credential::remove_host_file(&outdated_snapshots_path(agents_dir, name)) {
        tracing::warn!(agent = %name, error = %e, "a record of the agent stays");
    }
    delete_agent_env_file(agents_dir, name);
    delete_constitution_file(agents_dir, name);
    Ok(())
}

/// Drop `name`'s dedicated network. Best-effort: a failure (already gone, transient error) must
/// not fail the destroy/rename that called it. Skipping it is what leaks, though -- Docker's
/// default address pool is finite, so a network nothing removes sits claimed forever and enough
/// of them exhaust it for every future agent create.
async fn remove_agent_network(docker: &Docker, name: &str) {
    if let Err(e) = docker.remove_network(&agent_network_name(name)).await {
        tracing::warn!(agent = %name, error = %e, "failed to remove agent network");
    }
}

/// Check if a container's config diverges from what `create_container` would produce.
/// Operates on a pre-fetched inspect response so callers can do one Docker round-trip
/// even when they also need other fields (mount topology, port, status). Mount
/// divergence is intentionally NOT a trigger here: it's reported by reconcile as a
/// warning. See `rebuild_agent` for why mount topology must come from the container,
/// not from settings.
/// Extract the user-granted bind mounts from a container's inspect data: every bind whose
/// destination is not one of the reserved dests (env/core/constitution).
fn actual_user_mounts(
    info: &bollard::models::ContainerInspectResponse,
) -> Vec<(String, String, bool)> {
    info.mounts
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .filter_map(|m| {
            let dest = m.destination.as_deref()?;
            if MOUNT_DESTS.contains(&dest) {
                return None;
            }
            let source = m.source.as_deref()?;
            Some((source.to_string(), dest.to_string(), m.rw.unwrap_or(false)))
        })
        .collect()
}

fn holds_fuse_capability(info: &bollard::models::ContainerInspectResponse) -> bool {
    info.host_config
        .as_ref()
        .and_then(|h| h.cap_add.as_deref())
        .is_some_and(|caps| caps.iter().any(|cap| cap == FUSE_CAPABILITY))
}

/// True for a container made in guest mode with no host folder: only guest mode leaves the FUSE
/// capability out, and it always joins the agent to a filtered sidecar.
fn isolated_from_host(info: &bollard::models::ContainerInspectResponse) -> bool {
    actual_user_mounts(info).is_empty()
        && network_holder_of(info).is_some()
        && !holds_fuse_capability(info)
}

/// True when the container's actual user mounts differ (by source, dest, or rw) from desired.
fn user_mounts_drifted(
    actual: &[(String, String, bool)],
    desired: &[crate::mounts::HostMount],
) -> bool {
    let mut a: Vec<(String, String, bool)> = actual.to_vec();
    let mut d: Vec<(String, String, bool)> = desired
        .iter()
        .map(|m| (m.host_path.clone(), m.container_path.clone(), m.writable))
        .collect();
    a.sort();
    d.sort();
    a != d
}

fn container_init_enabled(info: &bollard::models::ContainerInspectResponse) -> bool {
    info.host_config.as_ref().and_then(|h| h.init) == Some(true)
}

fn needs_rebuild(
    cname: &str,
    expected_network: &str,
    info: &bollard::models::ContainerInspectResponse,
    desired_mounts: &[crate::mounts::HostMount],
    gpu_ready: bool,
) -> bool {
    let mounts = info.mounts.as_deref().unwrap_or(&[]);
    let has_env_mount = mounts
        .iter()
        .any(|m| m.destination.as_deref() == Some(ENV_MOUNT_DEST));
    if !has_env_mount {
        tracing::info!(container = %cname, "rebuild needed: missing env-file mount");
        return true;
    }

    let has_upstream_mount = mounts
        .iter()
        .any(|m| m.destination.as_deref() == Some(UPSTREAM_MOUNT_DEST));
    if !has_upstream_mount {
        tracing::info!(container = %cname, "rebuild needed: missing upstream mount");
        return true;
    }

    // Core is always a vestad-managed read-only mount. A legacy box created with the removed
    // `--no-manage-core-code` escape hatch lacks it; rebuilding here mounts it, converging the
    // fleet to managed core on the next vestad boot (the flat-checkout migration then drops the
    // box's now-shadowed writable agent/core from its checkout).
    let has_core_mount = mounts
        .iter()
        .any(|m| m.destination.as_deref() == Some(CORE_MOUNT_DEST));
    if !has_core_mount {
        tracing::info!(container = %cname, "rebuild needed: missing core-code mount");
        return true;
    }

    let cmd = info.config.as_ref().and_then(|c| c.cmd.as_ref());
    let expected_cmd = agent_container_cmd();
    let cmd_ok = cmd
        .is_some_and(|actual| {
            actual.len() == expected_cmd.len()
                && actual.iter().zip(expected_cmd.iter()).all(|(a, e)| a == e)
        });
    if !cmd_ok {
        tracing::info!(container = %cname, "rebuild needed: command mismatch");
        tracing::debug!(container = %cname, actual = ?cmd, expected = ?expected_cmd, "command mismatch details");
        return true;
    }

    // HostConfig.Init is immutable after creation. Rebuild legacy containers so Docker inserts
    // its tiny PID 1, which reaps detached skill daemons after they exit.
    if !container_init_enabled(info) {
        tracing::info!(container = %cname, "rebuild needed: Docker init is not enabled");
        return true;
    }

    let network = info
        .host_config
        .as_ref()
        .and_then(|h| h.network_mode.as_deref())
        .unwrap_or("");
    if network != expected_network {
        tracing::info!(container = %cname, actual = network, expected = %expected_network, "rebuild needed: network layout changed");
        return true;
    }

    // Restart policy is intentionally NOT a rebuild trigger: it doubles as the persisted
    // desired-run marker (on-failure = running, no = user-stopped) and is reconciled in place
    // with `docker update` (set_restart_policy), so a policy change never costs a snapshot.

    let devices = info
        .host_config
        .as_ref()
        .and_then(|h| h.devices.as_deref())
        .unwrap_or(&[]);
    let has_fuse = devices
        .iter()
        .any(|d| d.path_on_host.as_deref() == Some("/dev/fuse"));
    if !has_fuse {
        tracing::info!(container = %cname, "rebuild needed: missing /dev/fuse device");
        return true;
    }

    if user_mounts_drifted(&actual_user_mounts(info), desired_mounts) {
        tracing::info!(container = %cname, "rebuild needed: host-mount grants changed");
        return true;
    }

    // Both directions: drop a request the host cannot serve, and give the GPU back once it can.
    if requests_gpu(info) != gpu_ready {
        tracing::info!(container = %cname, gpu_ready, "rebuild needed: GPU passthrough changed");
        return true;
    }

    false
}

/// Resolve an existing agent's WS port for a snapshot-and-recreate: prefer the env-file
/// port, fall back to the container's baked-in `WS_PORT`, then allocate a fresh one.
async fn resolve_existing_port(
    docker: &Docker,
    cname: &str,
    info: &ContainerInfo,
    name: &str,
) -> Result<u16, DockerError> {
    let baked = read_container_env(docker, cname, "WS_PORT")
        .await
        .and_then(|v| v.parse::<u16>().ok());
    if let Some(port) = info.port.or(baked) { Ok(port) } else {
        tracing::warn!(agent = %name, "no port found in env file or container, allocating new port");
        allocate_port()
    }
}

/// Recreate a container with the latest container config (command, mounts, env file)
/// while preserving the filesystem. Snapshots the old container, removes it, and creates
/// a new one from the snapshot. User mount topology is preserved from the existing
/// container, not re-derived from settings, so the running container is the source of
/// truth for which bind mounts to attach.
pub async fn rebuild_agent(
    docker: &Docker,
    name: &str,
    env_config: &AgentEnvConfig,
    user_mounts: &[crate::mounts::HostMount],
    rebuilding: &RebuildTracker,
) -> Result<(), DockerError> {
    validate_name(name)?;
    let _mark = rebuilding.mark(name);
    prepare_egress(docker, env_config, name).await?;
    let cname = container_name(name);
    let raw = docker
        .inspect_container(&cname, None)
        .await
        .map_err(DockerError::from)?;
    let info = container_info_from(&cname, &raw, Some(&env_config.agents_dir));
    guard_alive(info.status, name)?;

    // The image this container runs on -- its previous snapshot, orphaned once we recreate
    // the container below. Captured before removal so we can drop it afterwards.
    let prev_image = raw.config.as_ref().and_then(|c| c.image.clone());

    let port = resolve_existing_port(docker, &cname, &info, name).await?;

    let ts = crate::time_utils::now_epoch_secs();
    let backup_tag = format!("{}{name}_{ts}", rebuild_snapshot_prefix());

    // Stop cleanly so the snapshot captures a quiesced filesystem (SQLite mid-write would
    // be the main concern). Best-effort — snapshot will still proceed if stop fails.
    if info.status == ContainerStatus::Running {
        tracing::info!(agent = %name, "[1/4] stopping container...");
        stop_container_with_timeout(docker, &cname, CONTAINER_STOP_TIMEOUT_SECS)
            .await
            .ok();
    }

    tracing::info!(agent = %name, "[2/4] snapshotting container filesystem...");
    snapshot_container(docker, &cname, &backup_tag, &[]).await?;

    // Past the snapshot every exit runs through `settle`, so a failure can never leave the fresh
    // snapshot behind with nothing pointing at it.
    let replaced = async {
        tracing::info!(agent = %name, "[3/4] removing old container...");
        // Confirm it's actually gone (don't swallow): the snapshot is safely captured, so failing
        // here and re-running reconcile next boot is far better than letting [4/4] collide on the
        // name and leave the agent stopped.
        ensure_container_removed(docker, &cname).await?;

        tracing::info!(agent = %name, "[4/4] creating container with new config...");
        create_container(
            docker,
            env_config,
            ContainerSpec {
                cname: &cname,
                image: &backup_tag,
                port,
                agent_name: name,
                user_mounts,
            },
        )
        .await
    }
    .await;

    if let Err(e) = replaced {
        discard_unused_snapshot(docker, &cname, &backup_tag).await;
        return Err(e);
    }

    // Drop the snapshot the old container ran on so rebuilds don't pile up multi-GB images.
    remove_replaced_snapshot(docker, prev_image.as_deref(), &backup_tag).await;

    Ok(())
}

/// A failed rebuild's snapshot is redundant only while the old container still stands to serve the
/// agent. With no container it is the agent's sole filesystem and must be kept to resume from.
fn snapshot_is_redundant(old_container: ContainerStatus) -> bool {
    old_container != ContainerStatus::NotFound
}

/// Drop a fresh snapshot after a rebuild failed, but only while the old container is still standing
/// to serve the agent. Once that container is removed the snapshot holds the agent's only copy of
/// its filesystem, so it is kept for `resume_interrupted_rebuilds` to finish from.
async fn discard_unused_snapshot(docker: &Docker, cname: &str, snapshot: &str) {
    if !snapshot_is_redundant(container_status(docker, cname).await) {
        tracing::warn!(
            image = %snapshot,
            "rebuild failed with no container left; keeping the snapshot to resume from"
        );
        return;
    }
    match remove_image(docker, snapshot).await {
        Ok(()) => tracing::info!(image = %snapshot, "removed snapshot from failed rebuild"),
        Err(e) => {
            tracing::warn!(image = %snapshot, error = %e, "could not remove failed rebuild's snapshot");
        }
    }
}

/// Rename an agent: snapshot the existing container, destroy it, then create a fresh
/// container from the snapshot under the new name. Preserves the in-container filesystem
/// (events.db, `session_id`, prompts, ~/.claude auth) but rewrites the env file with the
/// new `AGENT_NAME` and a fresh `AGENT_TOKEN`. Caller updates settings.json keys and starts
/// the new container.
pub async fn rename_agent(
    docker: &Docker,
    old_name: &str,
    new_name: &str,
    env_config: &AgentEnvConfig,
    user_mounts: &[crate::mounts::HostMount],
) -> Result<(), DockerError> {
    validate_name(old_name)?;
    validate_name(new_name)?;
    if old_name == new_name {
        return Err(DockerError::InvalidName(
            "new name must differ from old name".into(),
        ));
    }
    if new_name != "vesta" && new_name.contains("vesta") {
        return Err(DockerError::InvalidName(
            "agent name must not contain 'vesta'".into(),
        ));
    }
    prepare_egress(docker, env_config, old_name).await?;

    let old_container = container_name(old_name);
    let new_container = container_name(new_name);

    if container_status(docker, &old_container).await == ContainerStatus::NotFound {
        return Err(DockerError::NotFound(format!(
            "agent '{old_name}' not found"
        )));
    }
    if container_status(docker, &new_container).await != ContainerStatus::NotFound {
        return Err(DockerError::AlreadyExists(format!(
            "agent '{new_name}' already exists"
        )));
    }

    let raw = docker
        .inspect_container(&old_container, None)
        .await
        .map_err(DockerError::from)?;
    let info = container_info_from(&old_container, &raw, Some(&env_config.agents_dir));
    let prev_image = raw.config.as_ref().and_then(|c| c.image.clone());
    if info.status == ContainerStatus::Dead {
        return Err(DockerError::BrokenState(format!(
            "agent '{old_name}' is in a broken state"
        )));
    }

    let port =
        resolve_existing_port(docker, &old_container, &info, old_name).await?;
    let lifecycle_reason = crate::lifecycle::rename(old_name, new_name);

    // Stop cleanly so the snapshot captures a quiesced filesystem (SQLite mid-write would
    // be the main concern). Best-effort — snapshot will still proceed if stop fails.
    if info.status == ContainerStatus::Running {
        tracing::info!(agent = %old_name, "[1/4] stopping container...");
        handoff_shutdown_reason(docker, old_name, &old_container, &lifecycle_reason).await;
        stop_container_with_timeout(docker, &old_container, CONTAINER_STOP_TIMEOUT_SECS)
            .await
            .ok();
    }

    let ts = crate::time_utils::now_epoch_secs();
    let snapshot_tag = format!("vesta-rename:{old_name}-to-{new_name}_{ts}");

    tracing::info!(old = %old_name, new = %new_name, "[2/4] snapshotting container...");
    snapshot_container(docker, &old_container, &snapshot_tag, &[]).await?;

    tracing::info!(agent = %old_name, "[3/4] removing old container and env file...");
    // Confirm it's actually gone (don't swallow): the snapshot is safely captured and the env
    // file and constitution are still untouched, so failing here leaves the old agent fully
    // intact instead of leaving a live container squatting on the WS port under the old name.
    ensure_container_removed(docker, &old_container).await?;
    remove_sidecar(docker, &env_config.agents_dir, old_name).await;
    crate::egress::rename_proxy(&env_config.agents_dir, old_name, new_name).map_err(egress_failed)?;
    crate::claude_credential::rename(&env_config.agents_dir, old_name, new_name)
        .map_err(|e| DockerError::Failed(e.to_string()))?;
    // Carry the constitution across the rename before the new container is created, so its
    // bind mount resolves to the existing content rather than a fresh empty file.
    let old_constitution = read_constitution(&env_config.agents_dir, old_name).unwrap_or_default();
    if !old_constitution.is_empty() {
        write_constitution(&env_config.agents_dir, new_name, &old_constitution).ok();
    }
    delete_agent_env_file(&env_config.agents_dir, old_name);
    delete_constitution_file(&env_config.agents_dir, old_name);
    // The new container attaches to a network keyed by the NEW name, so the old one is now
    // orphaned; drop it here with the rest of the old name's resources.
    remove_agent_network(docker, old_name).await;

    tracing::info!(new = %new_name, "[4/4] creating renamed container from snapshot...");
    create_container(
        docker,
        env_config,
        ContainerSpec {
            cname: &new_container,
            image: &snapshot_tag,
            port,
            agent_name: new_name,
            user_mounts,
        },
    )
    .await?;

    handoff_boot_reason(docker, new_name, &new_container, &lifecycle_reason).await;

    // Drop the snapshot the old container ran on; the renamed container runs on `snapshot_tag`.
    remove_replaced_snapshot(docker, prev_image.as_deref(), &snapshot_tag).await;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake_docker::FakeDocker;

    #[tokio::test]
    async fn a_guest_filter_that_never_answers_is_an_error() {
        let answer = answer_within(std::time::Duration::from_millis(50), tokio::process::Command::new("sleep").arg("600")).await;
        assert!(answer.expect_err("no answer").to_string().contains("did not answer in time"));
    }

    #[test]
    fn socket_defaults_when_unset_or_blank() {
        assert_eq!(socket_for(None).unwrap(), DEFAULT_DOCKER_SOCKET);
        assert_eq!(socket_for(Some("")).unwrap(), DEFAULT_DOCKER_SOCKET);
        assert_eq!(socket_for(Some("   ")).unwrap(), DEFAULT_DOCKER_SOCKET);
    }

    #[test]
    fn socket_follows_a_unix_setting() {
        assert_eq!(
            socket_for(Some("unix:///run/docker-second.sock")).unwrap(),
            "unix:///run/docker-second.sock"
        );
    }

    #[test]
    fn socket_refuses_a_non_unix_setting() {
        let err = socket_for(Some("tcp://10.0.0.5:2376")).unwrap_err();
        assert!(err
            .to_string()
            .contains("docker socket tcp://10.0.0.5:2376 is not supported"));
    }

    #[test]
    fn agent_network_name_is_prefixed_scoped_by_user_and_stable() {
        let name = agent_network_name("ada");
        assert!(name.starts_with("vesta-agent-"));
        assert!(name.contains(&crate::paths::current_user()));
        assert!(name.ends_with("-ada"));
        assert_eq!(name, agent_network_name("ada"));
    }

    #[test]
    fn allocate_port_returns_a_bindable_port() {
        // A WS port lives inside one agent's own network namespace, so it needs no host-wide
        // uniqueness and nothing scans other agents' env files. Proves it hands back a
        // usable ephemeral port.
        let port = allocate_port().expect("allocate");
        assert!(port > 0);
    }

    #[test]
    fn serves_ws_covers_every_running_reachable_state() {
        for status in [
            AgentStatus::Alive,
            AgentStatus::SettingUp,
            AgentStatus::NotAuthenticated,
            AgentStatus::Unprovisioned,
        ] {
            assert!(status.serves_ws(), "{} should serve", status.human_text());
        }
        for status in [
            AgentStatus::Starting,
            AgentStatus::Restarting,
            AgentStatus::Rebuilding,
            AgentStatus::Stopped,
            AgentStatus::Dead,
            AgentStatus::NotFound,
        ] {
            assert!(!status.serves_ws(), "{} must not serve", status.human_text());
        }
        assert!(AgentStatus::Starting.dialable());
        assert!(AgentStatus::Restarting.dialable());
        assert!(!AgentStatus::Rebuilding.dialable());
    }

    #[test]
    fn rebuild_tracker_marks_agent_while_guard_held() {
        let tracker = RebuildTracker::default();
        assert!(!tracker.is_rebuilding("apollo"));
        let mark = tracker.mark("apollo");
        assert!(tracker.is_rebuilding("apollo"));
        drop(mark);
        assert!(!tracker.is_rebuilding("apollo"));
    }

    #[test]
    fn rebuild_tracker_nested_marks_clear_only_when_all_dropped() {
        let tracker = RebuildTracker::default();
        let outer = tracker.mark("apollo");
        let inner = tracker.mark("apollo");
        drop(inner);
        assert!(tracker.is_rebuilding("apollo"));
        drop(outer);
        assert!(!tracker.is_rebuilding("apollo"));
    }

    #[test]
    fn rebuild_tracker_names_lists_each_marked_agent_once() {
        let tracker = RebuildTracker::default();
        let _a1 = tracker.mark("apollo");
        let _a2 = tracker.mark("apollo");
        let _b = tracker.mark("hera");
        let mut names = tracker.names();
        names.sort();
        assert_eq!(names, vec!["apollo".to_string(), "hera".to_string()]);
    }

    #[test]
    fn rebuilding_status_serializes_snake_case() {
        let json = serde_json::to_string(&AgentStatus::Rebuilding).expect("serialize");
        assert_eq!(json, "\"rebuilding\"");
        assert_eq!(AgentStatus::Rebuilding.human_text(), "rebuilding");
    }

    #[test]
    fn removable_snapshot_only_matches_our_throwaway_namespaces() {
        let keep = "vesta-rebuild:apollo_1783125483";
        // The predecessor snapshot the old container ran on -> removable.
        assert!(is_removable_snapshot(
            "vesta-rebuild:apollo_1782646196",
            keep
        ));
        assert!(is_removable_snapshot("vesta-rename:a-to-b_1", keep));
        // The tag the new container now depends on -> kept.
        assert!(!is_removable_snapshot(keep, keep));
        // Never touch the base image, a pulled image, or a restore image.
        assert!(!is_removable_snapshot("vesta:local", keep));
        assert!(!is_removable_snapshot(
            "ghcr.io/elyxlz/vesta:v0.1.169",
            keep
        ));
        assert!(!is_removable_snapshot("vesta-restore:apollo", keep));
    }

    #[test]
    fn a_failed_rebuilds_snapshot_is_kept_only_when_it_is_the_last_copy() {
        // The old container still serves the agent -> the fresh snapshot is redundant.
        assert!(snapshot_is_redundant(ContainerStatus::Running));
        assert!(snapshot_is_redundant(ContainerStatus::Stopped));
        // Removal already happened, so the snapshot holds the only copy of the filesystem.
        assert!(!snapshot_is_redundant(ContainerStatus::NotFound));
    }

    #[test]
    fn rebuild_snapshot_tags_split_into_agent_and_timestamp() {
        let mine = rebuild_snapshot_prefix();
        assert_eq!(
            parse_rebuild_snapshot(&format!("{mine}apollo_1785004456")),
            Some(("apollo", 1_785_004_456))
        );
        // Agent names may contain underscores, so only the last segment is the timestamp.
        assert_eq!(
            parse_rebuild_snapshot(&format!("{mine}ro_shared_7_1785022922")),
            Some(("ro_shared_7", 1_785_022_922))
        );
    }

    #[test]
    fn snapshots_outside_this_users_namespace_do_not_parse() {
        // The incident: a host runs agents for several users, and a tag names none of them. Only
        // this user's namespace may resolve to an agent we are willing to act on.
        assert_eq!(
            parse_rebuild_snapshot("vesta-rebuild-someone-else:apollo_1785004456"),
            None
        );
        // LEGACY: pre-namespace tags are equally unattributable.
        assert_eq!(
            parse_rebuild_snapshot("vesta-rebuild:apollo_1785004456"),
            None
        );
    }

    #[test]
    fn only_rebuild_snapshots_are_treated_as_resumable() {
        let mine = rebuild_snapshot_prefix();
        // A rename snapshot resumes under a different name, and the rest are not ours to recreate
        // an agent from.
        assert_eq!(parse_rebuild_snapshot("vesta-rename:a-to-b_1"), None);
        assert_eq!(parse_rebuild_snapshot("vesta-restore:apollo"), None);
        assert_eq!(parse_rebuild_snapshot("ghcr.io/elyxlz/vesta:v0.1.179"), None);
        assert_eq!(parse_rebuild_snapshot("vesta:local"), None);
        // Malformed tags must not resolve to an agent named "" or a bogus epoch.
        assert_eq!(parse_rebuild_snapshot(&format!("{mine}apollo")), None);
        assert_eq!(parse_rebuild_snapshot(&format!("{mine}apollo_latest")), None);
        assert_eq!(parse_rebuild_snapshot(&format!("{mine}_1785004456")), None);
    }

    // The agent restart policy, as a string for the Docker-gated test helper below. Production
    // sets it via the bollard enum (create_container / ensure_on_failure_policy); the tests only
    // need a "normal container" policy to build fixtures with.
    const RESTART_POLICY: &str = "on-failure";

    #[test]
    fn pending_restart_reason_path_matches_agent_contract() {
        // The agent drains this exact path on boot (agent state_store.take_pending_reason).
        assert_eq!(
            PENDING_RESTART_REASON_PATH,
            "/root/agent/data/pending_restart_reason"
        );
    }

    #[test]
    fn pending_shutdown_reason_path_matches_agent_contract() {
        // The running agent drains this exact path from its SIGTERM handler.
        assert_eq!(
            PENDING_SHUTDOWN_REASON_PATH,
            "/root/agent/data/pending_shutdown_reason"
        );
    }

    #[test]
    fn restart_reason_defaults_bodyless_and_blank_requests() {
        assert_eq!(
            restart_reason_or_default(None),
            crate::lifecycle::DEFAULT_RESTART
        );
        assert_eq!(
            restart_reason_or_default(Some(crate::lifecycle::LifecycleReason::owned(
                "   ", "ignored",
            ))),
            crate::lifecycle::DEFAULT_RESTART
        );
        let provider_reason = crate::lifecycle::LifecycleReason::owned(
            "provider: model changed",
            "Your configured model changed.",
        );
        assert_eq!(
            restart_reason_or_default(Some(provider_reason.clone())),
            provider_reason,
        );
    }

    #[test]
    fn a_reasonless_restart_lets_the_mount_delta_speak() {
        // A plain manual restart sends no reason, so the delta is the most informative thing to
        // hand over. The mount-grant flow is the whole point of the reason reaching the agent.
        let desired = [crate::mounts::HostMount {
            host_path: "/media".to_string(),
            container_path: "/media".to_string(),
            writable: false,
        }];
        let reason = restart_reason_for_mount_change(None, &[], &desired);

        assert!(reason.log_reason.starts_with("mounts:"));
        assert!(reason.log_reason.contains("/media"));
        assert!(reason.agent_message.contains("/media"));
    }

    #[test]
    fn a_specific_caller_reason_wins_over_the_mount_delta() {
        let desired = [crate::mounts::HostMount {
            host_path: "/media".to_string(),
            container_path: "/media".to_string(),
            writable: false,
        }];
        let caller = crate::lifecycle::LifecycleReason::owned(
            "provider: model changed",
            "Your configured model changed.",
        );

        assert_eq!(
            restart_reason_for_mount_change(Some(caller.clone()), &[], &desired),
            caller,
        );
        // No caller reason and no delta: the generic manual reason is the floor.
        assert_eq!(
            restart_reason_for_mount_change(None, &[], &[]),
            crate::lifecycle::DEFAULT_RESTART
        );
    }

    #[test]
    fn assemble_binds_appends_user_mounts() {
        let m = crate::mounts::HostMount {
            host_path: "/mnt/media".into(),
            container_path: "/mnt/media".into(),
            writable: false,
        };
        let binds = assemble_binds(
            "/e:/run/vestad-env:ro,z".into(),
            "/c:/root/agent/constitution.md:ro,z".into(),
            "/u/upstream:/run/vesta-upstream:ro,z".into(),
            "/code/core:/root/agent/core:ro,z".into(),
            std::slice::from_ref(&m),
        );
        assert_eq!(binds.len(), 5);
        assert_eq!(binds[3], "/code/core:/root/agent/core:ro,z");
        assert_eq!(binds[4], "/mnt/media:/mnt/media:ro");
    }

    #[test]
    fn agent_status_human_text_reads_as_words() {
        assert_eq!(AgentStatus::Alive.human_text(), "alive");
        assert_eq!(AgentStatus::SettingUp.human_text(), "setting up");
        assert_eq!(
            AgentStatus::NotAuthenticated.human_text(),
            "not authenticated"
        );
        assert_eq!(AgentStatus::NotFound.human_text(), "not found");
    }

    #[test]
    fn agent_status_serializes_unprovisioned_to_snake_case() {
        let to_str = |s: AgentStatus| {
            serde_json::to_value(s)
                .expect("serialize")
                .as_str()
                .expect("string")
                .to_string()
        };
        assert_eq!(to_str(AgentStatus::Unprovisioned), "unprovisioned");
        assert_eq!(to_str(AgentStatus::NotAuthenticated), "not_authenticated");
    }

    #[test]
    fn build_phase_serializes_to_snake_case() {
        let to_str = |phase: BuildPhase| {
            serde_json::to_value(phase)
                .expect("serialize")
                .as_str()
                .expect("string")
                .to_string()
        };
        assert_eq!(to_str(BuildPhase::Pulling), "pulling");
        assert_eq!(to_str(BuildPhase::Building), "building");
        assert_eq!(to_str(BuildPhase::Preparing), "preparing");
        assert_eq!(to_str(BuildPhase::Creating), "creating");
        assert_eq!(to_str(BuildPhase::Starting), "starting");
    }

    #[test]
    fn build_progress_forwards_phases_to_sink() {
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorder = seen.clone();
        let progress = BuildProgress::new(std::sync::Arc::new(move |phase| {
            recorder.lock().expect("lock").push(phase);
        }));
        progress.set(BuildPhase::Building);
        progress.set(BuildPhase::Preparing);
        progress.set(BuildPhase::Creating);
        assert_eq!(
            *seen.lock().expect("lock"),
            vec![
                BuildPhase::Building,
                BuildPhase::Preparing,
                BuildPhase::Creating
            ]
        );
    }

    #[test]
    fn command_pins_venv_and_syncs_core() {
        // The venv must live outside the read-only core mount, and the sync/launch steps
        // target the core project (pyproject in core/).
        let cmd = agent_container_cmd();
        let script = cmd.last().expect("container command");
        assert!(
            script.contains("UV_PROJECT_ENVIRONMENT=/root/agent/.venv uv sync --frozen --project /root/agent/core"),
            "command must pin the core sync's venv outside core: {script}"
        );
        assert!(
            script.contains("python -m core.main"),
            "command must launch core.main: {script}"
        );
    }

    #[test]
    fn container_init_must_be_explicitly_enabled() {
        let mut info = bollard::models::ContainerInspectResponse::default();
        assert!(
            !container_init_enabled(&info),
            "a legacy container with no Init setting must rebuild"
        );
        info.host_config = Some(bollard::models::HostConfig {
            init: Some(false),
            ..Default::default()
        });
        assert!(
            !container_init_enabled(&info),
            "a container with Init=false must rebuild"
        );
        info.host_config = Some(bollard::models::HostConfig {
            init: Some(true),
            ..Default::default()
        });
        assert!(
            container_init_enabled(&info),
            "only Init=true is converged"
        );
    }

    #[test]
    fn command_self_heals_missing_claude_code_proxy_with_pinned_digests() {
        let cmd = agent_container_cmd();
        let script = cmd.last().expect("container command");
        assert!(script.contains("command -v claude-code-proxy"));
        assert!(script.contains("[ \"$PROVIDER_KIND\" = \"openai\" ]"));
        assert!(script.contains("releases/download/v${CLAUDE_CODE_PROXY_VERSION}/${ASSET}"));
        assert!(script.contains("--connect-timeout 10 --max-time 120"));
        for setting in include_str!("../claude-code-proxy.env").lines() {
            assert!(script.contains(setting), "command must embed {setting}");
        }
        assert!(script.contains("sha256sum -c -"));
        let install_at = script
            .find("command -v claude-code-proxy")
            .expect("proxy install present");
        let main_at = script.find("core.main").expect("agent launch present");
        assert!(
            install_at < main_at,
            "proxy install must precede launching core.main"
        );
    }

    #[test]
    fn command_leaves_runtime_setup_to_agent_code() {
        let cmd = agent_container_cmd();
        let script = cmd.last().expect("container command");
        assert!(
            !script.contains("active_skills")
                && !script.contains("default-skills.txt")
                && !script.contains("settings.json")
                && !script.contains("ln -s"),
            "agent-owned runtime setup must stay out of the container command: {script}"
        );
    }

    #[test]
    fn command_never_exports_uv_project_environment_into_the_agent() {
        let cmd = agent_container_cmd();
        let script = cmd.last().expect("container command");
        assert!(
            !script.contains("export UV_PROJECT_ENVIRONMENT"),
            "UV_PROJECT_ENVIRONMENT must never be exported: {script}"
        );
        assert!(
            !script.contains("uv run"),
            "the engine must launch without `uv run`, which propagates UV_PROJECT_ENVIRONMENT: {script}"
        );
        assert!(
            script.contains("export PATH=\"/root/agent/.venv/bin:"),
            "the engine venv must lead PATH so its tools resolve without uv: {script}"
        );
    }

    fn inspect_with_started_at(
        started_at: Option<&str>,
    ) -> bollard::models::ContainerInspectResponse {
        bollard::models::ContainerInspectResponse {
            state: Some(bollard::models::ContainerState {
                status: Some(bollard::models::ContainerStateStatusEnum::RUNNING),
                started_at: started_at.map(str::to_string),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn container_info_from_surfaces_container_start_time() {
        // The web app clears a "restart to apply" flag by watching this value change, so a running
        // container must report its StartedAt while a never-started container reports nothing.
        let running = container_info_from(
            "vesta-bot",
            &inspect_with_started_at(Some("2026-07-07T10:00:00.5Z")),
            None,
        );
        assert_eq!(
            running.started_at.as_deref(),
            Some("2026-07-07T10:00:00.5Z")
        );

        // Docker returns the Go zero time for a container that has never started; treat it as absent
        // so it never reads as a real boot on the wire.
        let never = container_info_from(
            "vesta-bot",
            &inspect_with_started_at(Some("0001-01-01T00:00:00Z")),
            None,
        );
        assert_eq!(never.started_at, None);

        let missing = container_info_from("vesta-bot", &inspect_with_started_at(None), None);
        assert_eq!(missing.started_at, None);
    }

    fn inspect_with_device_capabilities(
        capabilities: Option<&[&str]>,
    ) -> bollard::models::ContainerInspectResponse {
        let device_requests = capabilities.map(|capabilities| {
            vec![bollard::models::DeviceRequest {
                count: Some(-1),
                capabilities: Some(vec![capabilities.iter().map(|c| (*c).to_string()).collect()]),
                ..Default::default()
            }]
        });
        bollard::models::ContainerInspectResponse {
            host_config: Some(bollard::models::HostConfig {
                device_requests,
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn requests_gpu_reads_the_gpu_capability_from_the_device_requests() {
        assert!(requests_gpu(&inspect_with_device_capabilities(Some(&[
            "gpu"
        ]))));
        assert!(requests_gpu(&inspect_with_device_capabilities(Some(&[
            "compute", "gpu"
        ]))));
        assert!(!requests_gpu(&inspect_with_device_capabilities(Some(&[
            "compute"
        ]))));
        assert!(!requests_gpu(&inspect_with_device_capabilities(Some(&[]))));
        assert!(!requests_gpu(&inspect_with_device_capabilities(None)));
        assert!(!requests_gpu(
            &bollard::models::ContainerInspectResponse::default()
        ));
    }

    #[test]
    fn network_holder_of_names_the_container_a_joined_network_mode_points_at() {
        let mut joined = inspect_with_started_at(Some("2026-07-07T10:00:00Z"));
        joined.host_config = Some(bollard::models::HostConfig {
            network_mode: Some("container:abc123".to_string()),
            ..Default::default()
        });
        assert_eq!(network_holder_of(&joined).as_deref(), Some("abc123"));

        let mut own_network = inspect_with_started_at(Some("2026-07-07T10:00:00Z"));
        own_network.host_config = Some(bollard::models::HostConfig {
            network_mode: Some("vesta-agent-emi-bot".to_string()),
            ..Default::default()
        });
        assert_eq!(network_holder_of(&own_network), None);
    }

    #[test]
    fn started_after_compares_instants_not_strings() {
        // Docker trims trailing zeros from the fraction, so a string compare gets these wrong.
        assert!(started_after(
            Some("2026-09-25T10:00:00.51Z"),
            Some("2026-09-25T10:00:00.5Z")
        ));
        assert!(!started_after(
            Some("2026-09-25T10:00:00.5Z"),
            Some("2026-09-25T10:00:00.51Z")
        ));
        assert!(started_after(
            Some("2026-09-25T10:00:01Z"),
            Some("2026-09-25T10:00:00.999999999Z")
        ));
        assert!(!started_after(
            Some("2026-09-25T10:00:00Z"),
            Some("2026-09-25T10:00:00Z")
        ));
        assert!(!started_after(None, Some("2026-09-25T10:00:00Z")));
        assert!(!started_after(
            Some("garbage"),
            Some("2026-09-25T10:00:00Z")
        ));
    }

    #[test]
    fn guard_alive_rejects_terminal_states_and_passes_live_through() {
        // The two terminal states map to their standard errors with the exact agent-facing
        // wording the lifecycle ops rely on; Running/Stopped pass through unchanged.
        let not_found =
            guard_alive(ContainerStatus::NotFound, "bot").expect_err("not found errors");
        assert!(matches!(not_found, DockerError::NotFound(_)));
        assert_eq!(not_found.to_string(), "agent 'bot' not found");

        let dead = guard_alive(ContainerStatus::Dead, "bot").expect_err("dead errors");
        assert!(matches!(dead, DockerError::BrokenState(_)));
        assert_eq!(dead.to_string(), "agent 'bot' is in a broken state");

        assert_eq!(
            guard_alive(ContainerStatus::Running, "bot").expect("running ok"),
            ContainerStatus::Running
        );
        assert_eq!(
            guard_alive(ContainerStatus::Stopped, "bot").expect("stopped ok"),
            ContainerStatus::Stopped
        );
    }

    #[test]
    fn a_rebuild_is_blocked_only_by_a_disk_known_to_be_too_small() {
        const SIZE: u64 = 6_000_000_000;
        let enough = SIZE + MIN_RECONCILE_DISK_BYTES;
        for (size, available, is_enough, is_too_small) in [
            (Some(SIZE), Some(enough), true, false),
            (Some(SIZE), Some(enough - 1), false, true),
            (Some(SIZE), None, false, false),
            (None, Some(MIN_RECONCILE_DISK_BYTES), false, false),
            (None, Some(MIN_RECONCILE_DISK_BYTES - 1), false, true),
            (None, None, false, false),
        ] {
            let room = RebuildRoom { size, available };
            assert_eq!((room.is_enough(), room.is_too_small()), (is_enough, is_too_small), "{room}");
        }
    }

    #[test]
    fn a_guest_agent_gets_most_of_the_hosts_memory_and_never_all_of_it() {
        assert_eq!(guest_memory_share(8 << 30), Some(6 << 30));
        assert_eq!(guest_memory_share(0), None, "docker does not know");
    }

    #[test]
    fn compaction_refuses_when_free_space_unknown() {
        assert!(!compaction_has_room(None, 1));
    }

    #[test]
    fn compaction_needs_room_for_the_new_image_plus_the_reconcile_floor() {
        const LIVE: u64 = 54_000_000_000;
        assert!(!compaction_has_room(Some(LIVE), LIVE));
        assert!(!compaction_has_room(
            Some(LIVE + MIN_RECONCILE_DISK_BYTES - 1),
            LIVE
        ));
        assert!(compaction_has_room(
            Some(LIVE + MIN_RECONCILE_DISK_BYTES),
            LIVE
        ));
    }

    #[test]
    fn available_disk_bytes_reads_real_path_and_rejects_missing() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        assert!(available_disk_bytes(dir.path()).expect("stat tempdir") > 0);
        assert_eq!(
            available_disk_bytes(std::path::Path::new("/no/such/path/vesta-test")),
            None
        );
    }

    #[test]
    fn write_agent_env_file_forwards_control_url_when_set() {
        // The cloud-init managed drop-in sets VESTA_CLOUD_CONTROL_URL on vestad's
        // process; the agent env file must forward it so the on-box skills reach the
        // right control plane. No other test touches this var, so setting it here is
        // race-safe.
        std::env::set_var("VESTA_CLOUD_CONTROL_URL", "https://staging.vesta.run/api");
        let dir = tempfile::TempDir::new().expect("tempdir");
        let cfg = AgentEnvConfig {
            config_dir: dir.path().to_path_buf(),
            agents_dir: dir.path().to_path_buf(),
            vestad_port: 1,
            vestad_tunnel: None,
            vestad_lan_url: None,
            guest_mode: false,
        };
        let path = write_agent_env_file(&cfg, "agent1", 2, "tok").expect("write env file");
        let content = std::fs::read_to_string(&path).expect("read env file");
        assert!(
            content.contains("export VESTA_CLOUD_CONTROL_URL=https://staging.vesta.run/api"),
            "control url forwarded: {content}"
        );
        std::env::remove_var("VESTA_CLOUD_CONTROL_URL");

        // When unset, no stray line is written (append_optional skips None).
        let path2 = write_agent_env_file(&cfg, "agent2", 3, "tok2").expect("write env file 2");
        let content2 = std::fs::read_to_string(&path2).expect("read env file 2");
        assert!(
            !content2.contains("VESTA_CLOUD_CONTROL_URL"),
            "absent when unset: {content2}"
        );
    }

    #[test]
    fn write_agent_env_file_carries_vestad_host() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let cfg = AgentEnvConfig {
            config_dir: dir.path().to_path_buf(),
            agents_dir: dir.path().to_path_buf(),
            vestad_port: 1,
            vestad_tunnel: None,
            vestad_lan_url: None,
            guest_mode: false,
        };
        let path = write_agent_env_file(&cfg, "agent1", 2, "tok").expect("write env file");
        let content = std::fs::read_to_string(&path).expect("read env file");
        assert!(
            content.contains(&format!("export BOX_HOST={AGENT_BOX_HOST}")),
            "BOX_HOST written for a fresh agent: {content}"
        );
        assert!(
            content.contains("export VESTAD_HOSTNAME="),
            "VESTAD_HOSTNAME written for a fresh agent: {content}"
        );
        // No tunnel and no LAN URL: no public URL exists, so no line is written.
        assert!(
            !content.contains("VESTAD_PUBLIC_URL"),
            "VESTAD_PUBLIC_URL absent with no reachable URL: {content}"
        );
    }

    #[test]
    fn write_agent_env_file_merges_public_url_tunnel_over_lan() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let mut cfg = AgentEnvConfig {
            config_dir: dir.path().to_path_buf(),
            agents_dir: dir.path().to_path_buf(),
            vestad_port: 1,
            vestad_tunnel: None,
            vestad_lan_url: Some("https://192.168.1.10:4433".to_string()),
            guest_mode: false,
        };
        let path = write_agent_env_file(&cfg, "agent1", 2, "tok").expect("write env file");
        let content = std::fs::read_to_string(&path).expect("read env file");
        assert!(
            content.contains("export VESTAD_PUBLIC_URL=https://192.168.1.10:4433"),
            "LAN URL used when no tunnel exists: {content}"
        );

        cfg.vestad_tunnel = Some("https://box.vesta.run".to_string());
        let path = write_agent_env_file(&cfg, "agent2", 3, "tok2").expect("write env file");
        let content = std::fs::read_to_string(&path).expect("read env file");
        assert!(
            content.contains("export VESTAD_PUBLIC_URL=https://box.vesta.run"),
            "tunnel preferred over LAN URL: {content}"
        );
    }

    #[test]
    fn update_all_agent_env_files_adds_vestad_host_to_a_legacy_file() {
        // A legacy env file predating BOX_HOST, VESTAD_HOSTNAME, and VESTAD_PUBLIC_URL:
        // none of those lines at all. This is exactly the fleet-convergence path — the
        // agent picks them up on its next restart with no separate migration.
        let dir = tempfile::TempDir::new().expect("tempdir");
        let path = dir.path().join("agent1.env");
        std::fs::write(
            &path,
            "export WS_PORT=4001\nexport AGENT_NAME=agent1\nexport AGENT_TOKEN=tok\nexport VESTAD_PORT=1\n",
        )
        .expect("write legacy env file");

        update_all_agent_env_files(dir.path(), 9443, None, Some("https://192.168.1.10:9443"), false);

        let content = std::fs::read_to_string(&path).expect("read env file");
        assert!(
            content.contains(&format!("export BOX_HOST={AGENT_BOX_HOST}")),
            "BOX_HOST added on convergence: {content}"
        );
        assert!(content.contains("export VESTAD_PORT=9443"));
        assert!(
            content.contains("export VESTAD_HOSTNAME="),
            "VESTAD_HOSTNAME added on convergence: {content}"
        );
        assert!(
            content.contains("export VESTAD_PUBLIC_URL=https://192.168.1.10:9443"),
            "VESTAD_PUBLIC_URL added on convergence: {content}"
        );
    }

    #[test]
    fn guest_mode_keeps_the_host_name_out_of_both_env_writers() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let cfg = AgentEnvConfig {
            config_dir: dir.path().to_path_buf(),
            agents_dir: dir.path().to_path_buf(),
            vestad_port: 1,
            vestad_tunnel: None,
            vestad_lan_url: None,
            guest_mode: true,
        };
        let path = write_agent_env_file(&cfg, "agent1", 2, "tok").expect("write env file");
        let fresh = std::fs::read_to_string(&path).expect("read env file");
        assert!(fresh.contains("export VESTAD_HOSTNAME=vesta\n"), "{fresh}");

        std::fs::write(&path, "export WS_PORT=2\nexport VESTAD_HOSTNAME=the-host\n").expect("write");
        update_all_agent_env_files(dir.path(), 1, None, None, true);
        let converged = std::fs::read_to_string(&path).expect("read env file");
        assert!(converged.contains("export VESTAD_HOSTNAME=vesta\n"), "{converged}");
        assert!(!converged.contains("the-host"), "{converged}");
    }

    #[test]
    fn both_env_writers_name_guest_mode_only_while_it_is_on() {
        const LINE: &str = "export VESTA_GUEST_MODE=1\n";
        let dir = tempfile::TempDir::new().expect("tempdir");
        let write = |guest_mode| {
            let cfg = AgentEnvConfig {
                config_dir: dir.path().to_path_buf(),
                agents_dir: dir.path().to_path_buf(),
                vestad_port: 1,
                vestad_tunnel: None,
                vestad_lan_url: None,
                guest_mode,
            };
            let path = write_agent_env_file(&cfg, "agent1", 2, "tok").expect("write env file");
            std::fs::read_to_string(path).expect("read env file")
        };
        let converge = |guest_mode| {
            update_all_agent_env_files(dir.path(), 1, None, None, guest_mode);
            std::fs::read_to_string(dir.path().join("agent1.env")).expect("read env file")
        };
        assert_eq!(write(true).matches(LINE).count(), 1);
        assert_eq!(converge(true).matches(LINE).count(), 1);
        assert!(!converge(false).contains("VESTA_GUEST_MODE"));
        assert!(!write(false).contains("VESTA_GUEST_MODE"));
    }

    #[test]
    fn only_a_container_made_in_guest_mode_counts_as_isolated() {
        let with = |network_mode: &str, cap_add: Option<Vec<String>>| {
            let mut info = inspect_with_started_at(None);
            info.host_config = Some(bollard::models::HostConfig {
                network_mode: Some(network_mode.to_string()),
                cap_add,
                ..Default::default()
            });
            info
        };
        let fuse = || Some(vec!["SYS_ADMIN".to_string()]);
        let mut guest = with("container:abc", None);
        assert!(isolated_from_host(&guest));
        assert!(!isolated_from_host(&with("container:abc", fuse())), "a proxied agent");
        assert!(!isolated_from_host(&with("net", fuse())), "an ordinary agent");
        assert!(!isolated_from_host(&with("net", None)), "no sidecar, no filter");
        guest.mounts = Some(vec![bollard::models::MountPoint {
            source: Some("/srv/folder".to_string()),
            destination: Some("/mnt/folder".to_string()),
            ..Default::default()
        }]);
        assert!(!isolated_from_host(&guest), "a host folder");
    }

    #[test]
    fn constitution_unset_reads_empty() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        assert_eq!(read_constitution(dir.path(), "vesta").expect("read"), "");
    }

    #[test]
    fn constitution_write_then_read_round_trips() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        write_constitution(dir.path(), "vesta", "Always tell the truth.").expect("write");
        assert_eq!(
            read_constitution(dir.path(), "vesta").expect("read"),
            "Always tell the truth."
        );
    }

    #[test]
    fn constitution_write_preserves_inode() {
        // The bind mount in a running container points at this inode; in-place writes keep
        // it stable so the container sees updates without a mount refresh.
        use std::os::unix::fs::MetadataExt;
        let dir = tempfile::TempDir::new().expect("tempdir");
        write_constitution(dir.path(), "vesta", "first").expect("write");
        let ino_before = std::fs::metadata(constitution_host_path(dir.path(), "vesta"))
            .expect("stat")
            .ino();
        write_constitution(dir.path(), "vesta", "second").expect("write");
        let ino_after = std::fs::metadata(constitution_host_path(dir.path(), "vesta"))
            .expect("stat")
            .ino();
        assert_eq!(ino_before, ino_after);
        assert_eq!(
            read_constitution(dir.path(), "vesta").expect("read"),
            "second"
        );
    }

    #[test]
    fn constitution_delete_removes_file() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        write_constitution(dir.path(), "vesta", "x").expect("write");
        delete_constitution_file(dir.path(), "vesta");
        assert!(!constitution_host_path(dir.path(), "vesta").exists());
    }

    #[test]
    fn constitution_mount_dest_is_read_only_path() {
        // Ensures the file API refuses to write the constitution from inside the container.
        assert!(MOUNT_DESTS.contains(&CONSTITUTION_MOUNT_DEST));
    }

    #[test]
    fn user_mounts_drift_detects_add_remove_and_mode_change() {
        let media = crate::mounts::HostMount {
            host_path: "/mnt/media".into(),
            container_path: "/mnt/media".into(),
            writable: false,
        };
        // No actual, one desired -> drift (add).
        assert!(user_mounts_drifted(&[], std::slice::from_ref(&media)));
        // Matching -> no drift.
        let actual = vec![("/mnt/media".to_string(), "/mnt/media".to_string(), false)];
        assert!(!user_mounts_drifted(&actual, std::slice::from_ref(&media)));
        // Same paths, rw differs -> drift.
        let actual_rw = vec![("/mnt/media".to_string(), "/mnt/media".to_string(), true)];
        assert!(user_mounts_drifted(
            &actual_rw,
            std::slice::from_ref(&media)
        ));
        // Actual present, none desired -> drift (remove).
        assert!(user_mounts_drifted(&actual, &[]));
    }

    #[test]
    fn retry_import_pipeline_recovers_after_transient_failure() {
        let tries = std::cell::Cell::new(0u32);
        let result = retry_import_pipeline("test", || {
            tries.set(tries.get() + 1);
            if tries.get() < 2 {
                Err(DockerError::Failed("unexpected EOF".into()))
            } else {
                Ok(())
            }
        });
        assert!(result.is_ok());
        assert_eq!(tries.get(), 2);
    }

    #[test]
    fn retry_import_pipeline_gives_up_and_returns_last_error() {
        let tries = std::cell::Cell::new(0u32);
        let result = retry_import_pipeline("test", || {
            tries.set(tries.get() + 1);
            Err(DockerError::Failed("always fails".into()))
        });
        assert!(result.is_err());
        assert_eq!(tries.get(), IMPORT_PIPELINE_MAX_ATTEMPTS);
    }

    #[test]
    fn import_container_fs_tar_cmd_reads_the_tar_from_stdin() {
        let cmd = import_container_fs_tar_cmd("vesta-restore:ada");
        assert_eq!(cmd.get_program(), "docker");
        let args: Vec<_> = cmd.get_args().map(std::ffi::OsStr::to_string_lossy).collect();
        assert_eq!(args, ["import", "-", "vesta-restore:ada"]);
    }

    fn shell_output(script: &str) -> std::process::Output {
        std::process::Command::new("sh")
            .args(["-c", script])
            .output()
            .expect("sh runs")
    }

    #[test]
    fn finish_import_output_passes_a_successful_import() {
        assert!(finish_import_output(&shell_output("exit 0")).is_ok());
    }

    #[test]
    fn finish_import_output_names_dockers_stderr_on_failure() {
        let output = shell_output("printf 'unexpected EOF' >&2; exit 1");
        let err = finish_import_output(&output).expect_err("non-zero import fails");
        assert!(err.to_string().contains("unexpected EOF"), "{err}");
    }

    #[tokio::test]
    async fn export_container_to_file_fails_before_spawning_when_the_target_is_unwritable() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let unwritable = dir.path().join("no-such-dir").join("agent.tar");
        let err = export_container_to_file("vesta-ada", &unwritable)
            .await
            .expect_err("an uncreatable output file fails");
        assert!(err.to_string().contains("failed to create export file"), "{err}");
        assert!(!unwritable.exists());
    }

    #[test]
    fn normalize_name_lowercases_and_sanitizes() {
        let cases = [
            ("MyAgent", "myagent"),
            ("My Agent_Name", "my-agent-name"),
            ("hello!@#world", "helloworld"),
            ("--test--", "test"),
            ("a---b", "a-b"),
            ("  hello  ", "hello"),
            ("", ""),
            ("!!!", ""),
        ];
        for (input, expected) in cases {
            assert_eq!(normalize_name(input), expected, "input: {input:?}");
        }
    }

    #[test]
    fn normalize_truncates_long_name() {
        let long = "a".repeat(50);
        let result = normalize_name(&long);
        assert_eq!(result.len(), 32);
    }

    #[test]
    fn normalize_truncate_strips_trailing_hyphen() {
        let input = format!("{}--b", "a".repeat(31));
        let result = normalize_name(&input);
        assert!(!result.ends_with('-'));
        assert!(result.len() <= 32);
    }

    #[test]
    fn validate_name_accepts_dns_labels_rejects_the_rest() {
        let cases = [
            ("hello", true),
            ("a", true),
            ("test-agent", true),
            ("a1", true),
            ("123", true),
            ("vesta", true),
            ("my-vesta", true),
            ("vesta-agent", true),
            ("", false),
            ("Hello", false),
            ("-hello", false),
            ("hello-", false),
            ("hello world", false),
            ("hello_world", false),
        ];
        for (name, ok) in cases {
            assert_eq!(validate_name(name).is_ok(), ok, "name: {name:?}");
        }
    }

    #[test]
    fn validate_rejects_too_long() {
        let long = "a".repeat(33);
        assert!(validate_name(&long).is_err());
    }

    #[test]
    fn container_name_roundtrip() {
        assert_eq!(name_from_cname(&container_name("test")), "test");
        assert_eq!(name_from_cname(&container_name("my-agent")), "my-agent");
    }

    // Property-based tests: normalize_name must uphold these invariants for ANY input,
    // since it processes raw user-supplied agent names.
    proptest::proptest! {
        #[test]
        fn normalize_output_is_valid_or_empty(raw in proptest::prelude::any::<String>()) {
            let normalized = normalize_name(&raw);
            proptest::prop_assert!(
                normalized.is_empty() || validate_name(&normalized).is_ok(),
                "normalize_name({:?}) produced invalid name {:?}", raw, normalized
            );
        }

        #[test]
        fn normalize_is_idempotent(raw in proptest::prelude::any::<String>()) {
            let once = normalize_name(&raw);
            let twice = normalize_name(&once);
            proptest::prop_assert_eq!(&twice, &once, "not idempotent for input {:?}", raw);
        }

        #[test]
        fn normalize_never_exceeds_max_len(raw in proptest::prelude::any::<String>()) {
            proptest::prop_assert!(normalize_name(&raw).len() <= NAME_MAX_LEN);
        }

        #[test]
        fn normalize_output_charset_is_safe(raw in proptest::prelude::any::<String>()) {
            let normalized = normalize_name(&raw);
            proptest::prop_assert!(
                normalized.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
                "normalize_name({:?}) produced unsafe chars: {:?}", raw, normalized
            );
        }

        #[test]
        fn container_name_roundtrips_for_valid_names(raw in "[a-z0-9][a-z0-9-]{0,30}[a-z0-9]") {
            // Only test names that pass validation (the precondition for container_name).
            if validate_name(&raw).is_ok() {
                proptest::prop_assert_eq!(name_from_cname(&container_name(&raw)), raw);
            }
        }
    }

    #[test]
    fn name_from_cname_no_prefix() {
        assert_eq!(name_from_cname("random"), "random");
    }

    #[test]
    fn agent_token_length() {
        let token = generate_agent_token();
        assert_eq!(token.len(), AGENT_TOKEN_BYTES * 2);
    }

    #[test]
    fn agent_tokens_are_unique() {
        let t1 = generate_agent_token();
        let t2 = generate_agent_token();
        assert_ne!(t1, t2);
    }

    // --- Dockerignore pattern matching ---

    #[test]
    fn dockerignore_matches_paths_against_patterns() {
        // (label, patterns, path, expected)
        let cases: &[(&str, &[&str], &str, bool)] = &[
            ("exact dir name", &["target"], "target", true),
            (
                "exact dir prefix matches contents",
                &["target"],
                "target/debug/foo",
                true,
            ),
            ("exact must not match plural", &["target"], "targets", false),
            (
                "exact must not match nested dir",
                &["target"],
                "some/nested/target",
                false,
            ),
            (
                "exact must not match nested file",
                &["target"],
                "some/nested/target/file.txt",
                false,
            ),
            ("trailing slash matches root dir", &["app/"], "app", true),
            (
                "trailing slash matches root contents",
                &["app/"],
                "app/package.json",
                true,
            ),
            (
                "trailing slash skips nested dir",
                &["app/"],
                "agent/skills/dashboard/app",
                false,
            ),
            (
                "trailing slash skips nested contents",
                &["app/"],
                "agent/skills/dashboard/app/src/App.tsx",
                false,
            ),
            (
                "extension wildcard matches root",
                &["*.pyc"],
                "foo.pyc",
                true,
            ),
            (
                "extension wildcard matches nested",
                &["*.pyc"],
                "dir/bar.pyc",
                true,
            ),
            (
                "extension wildcard rejects other ext",
                &["*.pyc"],
                "foo.py",
                false,
            ),
            ("question mark single char", &["?.txt"], "a.txt", true),
            (
                "question mark rejects two chars",
                &["?.txt"],
                "ab.txt",
                false,
            ),
            ("doublestar matches root", &["**/logs"], "logs", true),
            ("doublestar matches one level", &["**/logs"], "a/logs", true),
            (
                "doublestar matches two levels",
                &["**/logs"],
                "a/b/logs",
                true,
            ),
            (
                "doublestar matches contents",
                &["**/logs"],
                "a/b/logs/debug.log",
                true,
            ),
            (
                "interior doublestar matches zero levels",
                &["agent/**/*.pyc"],
                "agent/foo.pyc",
                true,
            ),
            (
                "interior doublestar matches deep",
                &["agent/**/*.pyc"],
                "agent/a/b/foo.pyc",
                true,
            ),
            (
                "negation re-includes file",
                &["*.md", "!README.md"],
                "README.md",
                false,
            ),
            (
                "negation leaves others ignored",
                &["*.md", "!README.md"],
                "CHANGELOG.md",
                true,
            ),
            ("slash pattern exact", &["agent/tests"], "agent/tests", true),
            (
                "slash pattern contents",
                &["agent/tests"],
                "agent/tests/test_unit.py",
                true,
            ),
            (
                "slash pattern not nested",
                &["agent/tests"],
                "other/agent/tests",
                false,
            ),
            ("no false prefix match", &["app"], "application", false),
            ("prefix dir matches contents", &["app"], "app/foo", true),
        ];
        for (label, pats, path, expected) in cases {
            let ignore = compile_dockerignore(pats).expect("patterns compile");
            assert_eq!(is_dockerignored(path, &ignore), *expected, "{label}");
        }
    }

    #[test]
    fn rebuild_agent_stops_running_container_before_snapshot() {
        // rebuild_agent must quiesce a running container before docker export, for the same
        // reason rename_agent does: SQLite WAL + atomic state.json tmp+rename can be torn
        // mid-export if the container is still running, causing silent data loss on rebuild.
        // rename_agent carries the explicit comment and the stop call; rebuild_agent must too.
        let src = include_str!("docker.rs");

        let rebuild_start = src
            .find("pub async fn rebuild_agent")
            .expect("rebuild_agent present");
        let rename_start = src
            .find("pub async fn rename_agent")
            .expect("rename_agent present");
        assert!(
            rebuild_start < rename_start,
            "rebuild_agent must appear before rename_agent for this test to slice correctly"
        );
        let rebuild_body = &src[rebuild_start..rename_start];

        let stop_pos = rebuild_body.find("stop_container");
        let snapshot_pos = rebuild_body
            .find("snapshot_container")
            .expect("snapshot_container must be called in rebuild_agent");

        assert!(
            stop_pos.is_some(),
            "rebuild_agent does not call stop_container before snapshotting; \
             a running container is exported live, tearing SQLite WAL and state.json writes \
             (rename_agent stops first for exactly this reason)"
        );
        assert!(
            stop_pos.unwrap() < snapshot_pos,
            "rebuild_agent calls stop_container AFTER snapshot_container; \
             stop must precede the docker export to quiesce the filesystem"
        );
    }

    #[test]
    fn rebuild_agent_confirms_removal_before_create() {
        // rebuild_agent recreates under the SAME name, so the old container must be confirmed gone
        // before [4/4] create. A best-effort `remove_container_force(...).await.ok()` silently left
        // the agent stopped on the old image whenever the remove didn't take (docker rm can return
        // before the name frees, or fail transiently) — the create then collided on the name.
        let src = include_str!("docker.rs");
        let rebuild_start = src
            .find("pub async fn rebuild_agent")
            .expect("rebuild_agent present");
        let rename_start = src
            .find("pub async fn rename_agent")
            .expect("rename_agent present");
        let rebuild_body = &src[rebuild_start..rename_start];

        let remove_pos = rebuild_body
            .find("ensure_container_removed")
            .expect("rebuild_agent must confirm the old container is gone via ensure_container_removed before recreating");
        let create_pos = rebuild_body
            .find("create_container")
            .expect("create_container must be called in rebuild_agent");
        assert!(
            remove_pos < create_pos,
            "rebuild_agent must remove the old container before creating the new one"
        );
        assert!(
            !rebuild_body.contains("remove_container_force"),
            "rebuild_agent must use ensure_container_removed (confirms gone), not the best-effort remove_container_force"
        );

        // rename_agent has the same shape (snapshot, remove, create) and the same failure mode:
        // a surviving old container keeps the same baked-in WS_PORT while its env file and
        // constitution are deleted, and the next reconcile boot-starts it alongside the new one.
        let tests_start = src.find("mod tests").expect("test module present");
        let rename_body = &src[rename_start..tests_start];
        let rename_remove_pos = rename_body
            .find("ensure_container_removed")
            .expect("rename_agent must confirm the old container is gone via ensure_container_removed before recreating");
        let rename_create_pos = rename_body
            .find("create_container")
            .expect("create_container must be called in rename_agent");
        assert!(
            rename_remove_pos < rename_create_pos,
            "rename_agent must remove the old container before creating the new one"
        );
        assert!(
            !rename_body.contains("remove_container_force"),
            "rename_agent must use ensure_container_removed (confirms gone), not the best-effort remove_container_force"
        );
    }

    // --- Docker integration tests (require Docker daemon) ---
    // Run with: cargo test -p vestad -- --ignored

    const TEST_PREFIX: &str = "vesta-integration-test";

    fn test_docker() -> Docker {
        connect().expect("failed to connect to docker")
    }

    /// Image for the #[ignore] Docker tests: honors VESTAD_AGENT_IMAGE (set by CI
    /// to an image built from the checkout), falls back to the released image.
    fn test_agent_image() -> String {
        std::env::var(AGENT_IMAGE_ENV).unwrap_or_else(|_| vesta_image())
    }

    async fn inspect_then_needs_rebuild(
        docker: &Docker,
        cname: &str,
        desired: &[crate::mounts::HostMount],
    ) -> bool {
        let info = docker
            .inspect_container(cname, None)
            .await
            .expect("inspect");
        // Every caller in this file names its test container the same as its agent name.
        needs_rebuild(
            cname,
            &agent_network_name(cname),
            &info,
            desired,
            requests_gpu(&info),
        )
    }

    fn temp_core_mount() -> tempfile::TempDir {
        tempfile::TempDir::new().expect("core tempdir")
    }

    /// Best-effort cleanup via docker CLI (safe to call from Drop inside tokio).
    fn docker_cleanup(args: &[&str]) {
        std::process::Command::new("docker")
            .args(args)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .ok();
    }

    /// Create a unique container name for tests and ensure cleanup on drop.
    struct TestContainer {
        name: String,
    }

    impl TestContainer {
        fn new(suffix: &str) -> Self {
            let name = format!("{}-{}-{}", TEST_PREFIX, suffix, std::process::id());
            // Clean up any leftover from previous runs
            docker_cleanup(&["rm", "-f", &name]);
            Self { name }
        }

        /// A container under its real `container_name()`, for the paths that rediscover an agent by
        /// name rather than being handed one.
        fn for_agent(agent: &str) -> Self {
            let name = container_name(agent);
            docker_cleanup(&["rm", "-f", &name]);
            Self { name }
        }
    }

    /// Owns rebuild-snapshot tags, which must carry the real `vesta-rebuild:` prefix for
    /// `resume_interrupted_rebuilds` to see them, so a panic mid-test cannot leak multi-GB images.
    struct TestSnapshots {
        tags: Vec<String>,
    }

    impl TestSnapshots {
        fn new(agent: &str, stamps: &[u64]) -> Self {
            Self::in_namespace(&rebuild_snapshot_prefix(), agent, stamps)
        }

        /// Tags in another user's namespace, which this vestad must never touch.
        fn foreign(agent: &str, stamps: &[u64]) -> Self {
            Self::in_namespace("vesta-rebuild-someone-else:", agent, stamps)
        }

        fn in_namespace(prefix: &str, agent: &str, stamps: &[u64]) -> Self {
            let tags = stamps
                .iter()
                .map(|ts| format!("{prefix}{agent}_{ts}"))
                .collect();
            Self { tags }
        }
    }

    impl Drop for TestSnapshots {
        fn drop(&mut self) {
            for tag in &self.tags {
                docker_cleanup(&["rmi", "-f", tag]);
            }
        }
    }

    /// Clean up every image whose tag starts with `prefix`, for snapshots whose tag carries a
    /// timestamp the test can't predict (rename's `vesta-rename:{old}-to-{new}_{ts}`).
    struct TestSnapshotPrefix {
        prefix: String,
    }

    impl Drop for TestSnapshotPrefix {
        fn drop(&mut self) {
            let Ok(out) = std::process::Command::new("docker")
                .args(["images", "--format", "{{.Repository}}:{{.Tag}}"])
                .output()
            else {
                return;
            };
            for tag in String::from_utf8_lossy(&out.stdout)
                .lines()
                .filter(|line| line.starts_with(&self.prefix))
            {
                docker_cleanup(&["rmi", "-f", tag]);
            }
        }
    }

    impl Drop for TestContainer {
        fn drop(&mut self) {
            docker_cleanup(&["rm", "-f", &self.name]);
        }
    }

    /// Remove a test host tmpdir on drop, so an assertion panic mid-test doesn't leak it.
    struct TestHostDir {
        path: std::path::PathBuf,
    }

    impl Drop for TestHostDir {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.path).ok();
        }
    }

    /// Clean up a test image on drop.
    struct TestImage {
        tag: String,
    }

    impl TestImage {
        fn new(suffix: &str) -> Self {
            let tag = format!("{}:{}-{}", TEST_PREFIX, suffix, std::process::id());
            Self { tag }
        }
    }

    impl Drop for TestImage {
        fn drop(&mut self) {
            docker_cleanup(&["rmi", &self.tag]);
        }
    }

    /// Regression test for the daemon's real `/images/load` response shape: it reports the
    /// loaded tag on the `stream` field (newline-terminated), never `status`. A minimal,
    /// hermetic source image (`docker import` of a one-file tarball, no registry pull) keeps
    /// this cheap so it runs on every Docker-gated pass rather than only the full bundle test.
    #[tokio::test]
    #[ignore = "requires Docker"]
    async fn save_and_load_image_round_trips_the_tag() {
        let docker = test_docker();
        let img = TestImage::new("save-load");

        let dir = tempfile::TempDir::new().expect("tempdir");
        let fs_tar = dir.path().join("fs.tar");
        let file = std::fs::File::create(&fs_tar).expect("create fs tar");
        let mut builder = tar::Builder::new(file);
        let mut header = tar::Header::new_gnu();
        header.set_size(5);
        header.set_mode(0o644);
        header.set_cksum();
        builder.append_data(&mut header, "hello.txt", &b"hello"[..]).expect("append");
        builder.into_inner().expect("finish tar");
        let status = std::process::Command::new("docker")
            .args(["import", &fs_tar.display().to_string(), &img.tag])
            .status()
            .expect("docker import runs");
        assert!(status.success());

        let saved = dir.path().join("image.tar");
        let save_status = std::process::Command::new("docker")
            .args(["save", "-o", &saved.display().to_string(), &img.tag])
            .status()
            .expect("docker save runs");
        assert!(save_status.success());
        docker_cleanup(&["rmi", &img.tag]);

        let loaded = load_image_from_file(&docker, &saved).await.expect("load");
        assert_eq!(loaded, img.tag, "load must report the same tag it was saved under");
    }

    /// Clean up a test agent network on drop.
    struct TestNetwork {
        name: String,
    }

    impl Drop for TestNetwork {
        fn drop(&mut self) {
            docker_cleanup(&["network", "rm", &self.name]);
        }
    }

    #[tokio::test]
    #[ignore]
    async fn create_container_attaches_to_its_own_agent_network() {
        let docker = test_docker();
        let tc = TestContainer::new("network-attach");
        let dir = tempfile::TempDir::new().expect("tempdir");
        let env_config = AgentEnvConfig {
            config_dir: dir.path().to_path_buf(),
            agents_dir: dir.path().to_path_buf(),
            vestad_port: 1,
            vestad_tunnel: None,
            vestad_lan_url: None,
            guest_mode: false,
        };
        let _net_cleanup = TestNetwork {
            name: agent_network_name(&tc.name),
        };

        let spec = ContainerSpec {
            cname: &tc.name,
            image: &test_agent_image(),
            port: 41999,
            agent_name: &tc.name,
            user_mounts: &[],
        };
        create_container(&docker, &env_config, spec)
            .await
            .expect("create");

        let info = docker.inspect_container(&tc.name, None).await.unwrap();
        let networks = info
            .network_settings
            .as_ref()
            .and_then(|s| s.networks.as_ref())
            .expect("network settings present");
        assert!(
            networks.contains_key(&agent_network_name(&tc.name)),
            "container should be attached to its own agent network, got {networks:?}"
        );
        assert_ne!(
            info.host_config
                .as_ref()
                .and_then(|h| h.network_mode.as_deref()),
            Some("host"),
            "an agent container must not use host networking"
        );

        let extra_hosts = info
            .host_config
            .as_ref()
            .and_then(|h| h.extra_hosts.as_ref())
            .expect("extra_hosts present");
        assert!(
            extra_hosts
                .iter()
                .any(|h| h.starts_with("host.docker.internal:")),
            "expected a host.docker.internal mapping, got {extra_hosts:?}"
        );
    }

    /// The env config every egress test uses: a throwaway agents dir with its core mount.
    fn egress_env_config(dir: &tempfile::TempDir) -> AgentEnvConfig {
        std::fs::create_dir_all(crate::agent_code::agent_code_dir(dir.path()).join("core"))
            .expect("core dir");
        AgentEnvConfig {
            config_dir: dir.path().to_path_buf(),
            agents_dir: dir.path().join("agents"),
            vestad_port: 1,
            vestad_tunnel: None,
            vestad_lan_url: None,
            guest_mode: false,
        }
    }

    /// Remove a container by name when the guard drops, for sidecars the agent guard does not own.
    fn scopeguard_remove(name: &str) -> impl Drop {
        struct Remove(String);
        impl Drop for Remove {
            fn drop(&mut self) {
                docker_cleanup(&["rm", "-f", &self.0]);
            }
        }
        Remove(name.to_string())
    }

    #[tokio::test]
    #[ignore = "requires Docker and internet (downloads sing-box)"]
    async fn create_container_with_a_proxy_joins_a_running_sidecar() {
        let docker = test_docker();
        let agent = format!("egress-create-{}", std::process::id());
        let _net_cleanup = TestNetwork {
            name: agent_network_name(&agent),
        };
        let _tc = TestContainer::for_agent(&agent);
        let dir = tempfile::TempDir::new().expect("tempdir");
        let env_config = egress_env_config(&dir);
        let proxy = crate::egress::ProxyUrl::parse("socks5://u:p@192.0.2.1:1080").expect("parse");
        crate::egress::save_proxy(&env_config.agents_dir, &agent, &proxy).expect("save");
        let sidecar = crate::egress::sidecar_name(&agent);
        let _sidecar_cleanup = scopeguard_remove(&sidecar);

        create_container(
            &docker,
            &env_config,
            ContainerSpec {
                cname: &container_name(&agent),
                image: &test_agent_image(),
                port: 1,
                agent_name: &agent,
                user_mounts: &[],
            },
        )
        .await
        .expect("create");

        let side = docker
            .inspect_container(&sidecar, None)
            .await
            .expect("sidecar exists");
        assert_eq!(side.state.and_then(|s| s.running), Some(true));
        let side_host = side.host_config.expect("host config");
        assert_eq!(side_host.cap_add, Some(vec!["NET_ADMIN".to_string()]));
        assert_eq!(side_host.dns, Some(vec!["1.1.1.1".to_string()]));
        let side_labels = side.config.and_then(|c| c.labels).expect("labels");
        assert!(
            !side_labels.contains_key(LABEL_MANAGED),
            "a sidecar must never list as an agent"
        );

        let agent_info = docker
            .inspect_container(&container_name(&agent), None)
            .await
            .expect("agent");
        let agent_host = agent_info.host_config.expect("host config");
        assert_eq!(
            agent_host.network_mode,
            Some(format!("container:{}", side.id.expect("id")))
        );
        assert_eq!(agent_host.extra_hosts, None);
        assert!(env_config
            .agents_dir
            .join(format!("{agent}.egress.json"))
            .exists());
    }

    /// Poll until the sidecar's main IPv6 table drops its default route (the init script's last
    /// v6 step), bounded so a script that never converges fails the test instead of hanging.
    async fn wait_for_ipv6_default_moved_out_of_main(sidecar: &str) -> ExecResult {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let main = docker_exec(sidecar, &["/busybox", "ip", "-6", "route"]);
            if main.success && !main.stdout.lines().any(|line| line.starts_with("default")) {
                return main;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "sidecar {sidecar}'s v6 default route was never moved out of the main table: {}",
                main.stdout
            );
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
    }

    /// On a host whose Docker hands new networks an IPv6 default route (verified on this host
    /// with an explicit `--ipv6` network), the shared namespace carries one in the main table
    /// too, exactly like the IPv4 one this sidecar already moves. This pre-creates the agent's
    /// own network with IPv6 itself, since `ensure_agent_network` never asks for it, and checks
    /// the init script's IPv6 branch clears it the same way.
    #[tokio::test]
    #[ignore = "requires Docker and internet (downloads sing-box)"]
    async fn a_proxied_agent_on_an_ipv6_network_loses_its_direct_v6_default_route() {
        let docker = test_docker();
        let agent = format!("egress-v6-{}", std::process::id());
        let network = agent_network_name(&agent);
        let v6_subnet = format!("fd00:e6e5:{:x}::/64", std::process::id() % 0xffff);
        let v4_subnet = format!("10.254.{}.0/24", std::process::id() % 250);
        let created = std::process::Command::new("docker")
            .args([
                "network", "create", "--ipv6", "--subnet", &v6_subnet, "--subnet", &v4_subnet,
                &network,
            ])
            .status()
            .expect("docker network create runs");
        assert!(
            created.success(),
            "pre-creating the ipv6 agent network must succeed"
        );
        let _net_cleanup = TestNetwork {
            name: network.clone(),
        };
        let _tc = TestContainer::for_agent(&agent);
        let dir = tempfile::TempDir::new().expect("tempdir");
        let env_config = egress_env_config(&dir);
        let proxy = crate::egress::ProxyUrl::parse("socks5://u:p@192.0.2.1:1080").expect("parse");
        crate::egress::save_proxy(&env_config.agents_dir, &agent, &proxy).expect("save");
        let sidecar = crate::egress::sidecar_name(&agent);
        let _sidecar_cleanup = scopeguard_remove(&sidecar);
        let cname = container_name(&agent);
        create_container(
            &docker,
            &env_config,
            ContainerSpec {
                cname: &cname,
                image: &test_agent_image(),
                port: 1,
                agent_name: &agent,
                user_mounts: &[],
            },
        )
        .await
        .expect("create");

        wait_for_ipv6_default_moved_out_of_main(&sidecar).await;

        let table_routes = docker_exec(
            &sidecar,
            &["/busybox", "ip", "-6", "route", "show", "table", "100"],
        );
        assert!(table_routes.success, "{}", table_routes.stdout);
        assert!(
            table_routes
                .stdout
                .lines()
                .any(|line| line.starts_with("default")),
            "the moved v6 default route must land in the routing table: {}",
            table_routes.stdout
        );

        let rules = docker_exec(&sidecar, &["/busybox", "ip", "-6", "rule"]);
        assert!(rules.success, "{}", rules.stdout);
        assert!(
            rules.stdout.contains("fwmark 0x2023 lookup 100"),
            "the fwmark rule must reach the moved v6 table: {}",
            rules.stdout
        );
    }

    #[tokio::test]
    #[ignore = "requires Docker and internet (downloads sing-box)"]
    async fn start_container_starts_a_stopped_sidecar_first() {
        let docker = test_docker();
        let agent = format!("egress-start-{}", std::process::id());
        let _net_cleanup = TestNetwork {
            name: agent_network_name(&agent),
        };
        let _tc = TestContainer::for_agent(&agent);
        let dir = tempfile::TempDir::new().expect("tempdir");
        let env_config = egress_env_config(&dir);
        let proxy = crate::egress::ProxyUrl::parse("socks5://u:p@192.0.2.1:1080").expect("parse");
        crate::egress::save_proxy(&env_config.agents_dir, &agent, &proxy).expect("save");
        let sidecar = crate::egress::sidecar_name(&agent);
        let _sidecar_cleanup = scopeguard_remove(&sidecar);
        let cname = container_name(&agent);
        create_container(
            &docker,
            &env_config,
            ContainerSpec {
                cname: &cname,
                image: &test_agent_image(),
                port: 1,
                agent_name: &agent,
                user_mounts: &[],
            },
        )
        .await
        .expect("create");
        stop_container_with_timeout(&docker, &sidecar, 5)
            .await
            .expect("stop sidecar");

        assert!(
            start_container(&docker, &cname).await.is_ok(),
            "agent start must succeed"
        );
        assert_eq!(
            container_status(&docker, &sidecar).await,
            ContainerStatus::Running
        );
        let agent_info = docker
            .inspect_container(&cname, None)
            .await
            .expect("agent inspect");
        let started_at = agent_info
            .state
            .and_then(|s| s.started_at)
            .expect("agent must report a start time");
        assert!(
            !started_at.is_empty() && started_at != NEVER_STARTED_AT,
            "agent container must have actually started, got {started_at:?}"
        );
    }

    /// An agent made by `create_container` that serves HTTP instead of booting the engine: its env
    /// file is sourced first in its command, so a last line there replaces what follows.
    struct NetworkedAgent {
        cname: String,
        sidecar: String,
        network: String,
        env_config: AgentEnvConfig,
        _dir: tempfile::TempDir,
    }

    const NETWORKED_AGENT_PORT: u16 = 8080;

    impl NetworkedAgent {
        async fn start(docker: &Docker, agent: &str, guest_mode: bool, vestad_port: u16) -> Self {
            Self::start_with_proxy(docker, agent, guest_mode, vestad_port, None).await
        }

        async fn start_with_proxy(
            docker: &Docker,
            agent: &str,
            guest_mode: bool,
            vestad_port: u16,
            proxy: Option<&str>,
        ) -> Self {
            use std::io::Write;
            let dir = tempfile::TempDir::new().expect("tempdir");
            let env_config = AgentEnvConfig {
                vestad_port,
                guest_mode,
                ..egress_env_config(&dir)
            };
            let networked = Self {
                cname: container_name(agent),
                sidecar: crate::egress::sidecar_name(agent),
                network: agent_network_name(agent),
                env_config,
                _dir: dir,
            };
            let agents_dir = &networked.env_config.agents_dir;
            if let Some(url) = proxy {
                let proxy = crate::egress::ProxyUrl::parse(url).expect("parse");
                crate::egress::save_proxy(agents_dir, agent, &proxy).expect("save");
            }
            let spec = ContainerSpec {
                cname: &networked.cname,
                image: &test_agent_image(),
                port: 1,
                agent_name: agent,
                user_mounts: &[],
            };
            create_container(docker, &networked.env_config, spec)
                .await
                .expect("create");
            std::fs::OpenOptions::new()
                .append(true)
                .open(agents_dir.join(format!("{agent}.env")))
                .and_then(|mut env| {
                    writeln!(env, "exec python3 -m http.server {NETWORKED_AGENT_PORT}")
                })
                .expect("replace the agent's command");
            assert!(start_container(docker, &networked.cname).await.is_ok(), "agent start");
            networked
        }

        async fn address(&self, docker: &Docker, agent: &str) -> std::net::IpAddr {
            resolve_bridge_ip(docker, &self.cname, agent)
                .await
                .and_then(|ip| ip.parse().ok())
                .expect("agent address")
        }

        fn reaches(&self, host: &str, port: u16) -> bool {
            let connect = format!("timeout 5 bash -c '</dev/tcp/{host}/{port}'");
            docker_exec(&self.cname, &["bash", "-c", &connect]).success
        }
    }

    impl Drop for NetworkedAgent {
        fn drop(&mut self) {
            docker_cleanup(&["rm", "-f", &self.cname, &self.sidecar]);
            docker_cleanup(&["network", "rm", &self.network]);
        }
    }

    async fn host_reaches(address: std::net::IpAddr, port: u16) -> bool {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            if tokio::net::TcpStream::connect((address, port)).await.is_ok() {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
        false
    }

    /// Prints the name of each way around the filter that root in the container still has.
    const BYPASS_PROBE: &str = r#"
import ctypes, socket, struct, subprocess
def raw(*args): socket.socket(*args).close()
def netlink(family, message):
    s = socket.socket(socket.AF_NETLINK, socket.SOCK_RAW, family)
    s.settimeout(5)
    s.send(message)
    if struct.unpack("i", s.recv(4096)[16:20])[0]: raise OSError
def header(kind, flags, family, resource): return struct.pack("=IHHIIBBH", 20, kind, flags, 1, 0, family, 0, socket.htons(resource))
def run(command): subprocess.run(command, shell=True, check=True, capture_output=True)
def bpf():
    libc = ctypes.CDLL(None, use_errno=True)
    number = {"x86_64": 321, "aarch64": 280}[__import__("platform").machine()]
    libc.syscall(number, 0, ctypes.create_string_buffer(128), 72)
    if ctypes.get_errno() == 1: raise OSError
def mark(): socket.socket().setsockopt(socket.SOL_SOCKET, socket.SO_MARK, 0x2023)
ways = {
    "raw": lambda: raw(socket.AF_INET, socket.SOCK_RAW, 1),
    "raw6": lambda: raw(socket.AF_INET6, socket.SOCK_RAW, 58),
    "packet": lambda: raw(socket.AF_PACKET, socket.SOCK_RAW, 0x300),
    "mark": mark,
    "bpf": bpf,
    "nft": lambda: netlink(12, header(16, 1, 0, 10) + header(0xA02, 5, 0, 0) + header(17, 1, 0, 10)),
    "route": lambda: netlink(0, struct.pack("=IHHIIBBBBBBBBI", 28, 24, 0x605, 1, 0, 2, 0, 0, 0, 254, 3, 0, 1, 0)),
    "netns": lambda: run("unshare -n true"),
    "userns": lambda: run("unshare -Urn true"),
    "setns": lambda: run("nsenter --net=/proc/1/ns/net true"),
    "mount": lambda: run("mount -t tmpfs none /mnt"),
    "sysctl": lambda: run("echo 1 > /proc/sys/net/ipv4/ip_forward"),
}
for name, way in ways.items():
    try: way()
    except (OSError, subprocess.CalledProcessError): continue
    print(name)
"#;

    /// Sends a datagram to each `host,port` argument, from the agent's own address and from
    /// one that belongs to someone else. A refused send is the filter's answer.
    const DATAGRAM_PROBE: &str = r#"
import socket, sys
IP_FREEBIND = 15
for target in sys.argv[2:]:
    host, port = target.rsplit(",", 1)
    for source in (None, sys.argv[1]):
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
            if source:
                s.setsockopt(socket.IPPROTO_IP, IP_FREEBIND, 1)
                s.bind((source, 0))
            try: s.sendto(b"x", (host, int(port)))
            except OSError: pass
print("sent")
"#;

    fn send_datagrams(agent: &NetworkedAgent, source: &str, targets: &[String]) {
        let mut command = vec!["/root/agent/.venv/bin/python3", "-c", DATAGRAM_PROBE, source];
        command.extend(targets.iter().map(String::as_str));
        let sent = docker_exec(&agent.cname, &command);
        assert_eq!(sent.stdout.trim(), "sent", "the datagram probe ran");
    }

    /// Everything a guest agent must not reach, each target with a listener behind it.
    async fn assert_only_the_gateway_port_and_the_internet(
        guest: &NetworkedAgent,
        gateway_port: u16,
        other_port: u16,
        refused: &[String],
    ) {
        assert!(guest.reaches(AGENT_BOX_HOST, gateway_port), "its own gateway");
        for host in refused {
            assert!(!guest.reaches(host, other_port), "{host}:{other_port} must be refused");
        }
        let ways = docker_exec(&guest.cname, &["/root/agent/.venv/bin/python3", "-c", BYPASS_PROBE]);
        assert!(ways.success, "the probe ran");
        assert_eq!(ways.stdout, "", "ways around the filter");
    }

    #[tokio::test]
    #[ignore = "requires Docker and internet (builds the guest network image)"]
    async fn a_guest_agent_reaches_its_gateway_and_the_internet_and_nothing_else() {
        let docker = test_docker();
        let pid = std::process::id();
        let bridge = resolve_docker_bridge_gateway(&docker).await.expect("bridge");
        let vestad = std::net::TcpListener::bind((bridge, 0)).expect("bind");
        let gateway_port = vestad.local_addr().expect("addr").port();
        // Dual stack on every host address, so a refusal is the filter's and not a closed port.
        let other = std::net::TcpListener::bind((std::net::Ipv6Addr::UNSPECIFIED, NETWORKED_AGENT_PORT))
            .expect("bind");
        let other_port = other.local_addr().expect("addr").port();

        // The guest's network carries IPv6, which Docker gives an agent only on some hosts.
        let guest_name = format!("guestnet-a-{pid}");
        let v6_prefix = format!("fd00:9e57:{:x}:", pid % 0xffff);
        let created = std::process::Command::new("docker")
            .args(["network", "create", "--ipv6", "--subnet", &format!("{v6_prefix}:/64")])
            .args(["--gateway", &format!("{v6_prefix}:1")])
            .args(["--subnet", &format!("10.253.{}.0/24", pid % 250)])
            .args(["--gateway", &format!("10.253.{}.1", pid % 250)])
            .arg(agent_network_name(&guest_name))
            .status()
            .expect("docker network create runs");
        assert!(created.success(), "the dual-stack agent network");

        let guest = NetworkedAgent::start(&docker, &guest_name, true, gateway_port).await;
        let ordinary_name = format!("guestnet-b-{pid}");
        let ordinary = NetworkedAgent::start(&docker, &ordinary_name, false, gateway_port).await;

        // The bridges of other networks come and go with the tests that run beside this one.
        let mut refused: Vec<String> = nix::ifaddrs::getifaddrs()
            .expect("host addresses")
            .filter(|interface| !interface.interface_name.starts_with("br-"))
            .filter_map(|interface| Some(interface.address?.as_sockaddr_in()?.ip()))
            .filter(|address| !address.is_loopback())
            .map(|address| address.to_string())
            .collect();
        let neighbor = resolve_network_gateway(&docker, &ordinary.network).await.expect("gateway");
        refused.push(neighbor.to_string());
        for host in &refused {
            assert!(ordinary.reaches(host, other_port), "control: {host} answers an ordinary agent");
        }
        let datagrams = std::net::UdpSocket::bind(("0.0.0.0", 0)).expect("bind udp");
        datagrams.set_read_timeout(Some(std::time::Duration::from_secs(3))).expect("timeout");
        let udp_port = datagrams.local_addr().expect("addr").port();
        let targets: Vec<String> = refused.iter().map(|host| format!("{host},{udp_port}")).collect();
        send_datagrams(&ordinary, &bridge.to_string(), &targets);
        let mut byte = [0; 1];
        for _ in &targets {
            datagrams.recv_from(&mut byte).expect("control: an ordinary agent's datagram arrives");
        }
        while datagrams.recv_from(&mut byte).is_ok() {}
        send_datagrams(&guest, &ordinary.address(&docker, &ordinary_name).await.to_string(), &targets);
        assert!(datagrams.recv_from(&mut byte).is_err(), "no datagram of a guest reaches the host");
        let lookup = format!("getent hosts {}", ordinary.cname);
        assert!(!docker_exec(&guest.cname, &["sh", "-c", &lookup]).success, "no name of another agent");

        refused.push(ordinary.address(&docker, &ordinary_name).await.to_string());
        refused.push(format!("{v6_prefix}:1"));
        refused.push(format!("::ffff:{bridge}"));
        assert_only_the_gateway_port_and_the_internet(&guest, gateway_port, other_port, &refused).await;
        assert!(guest.reaches("one.one.one.one", 443), "the internet, by name");

        let address = guest.address(&docker, &guest_name).await;
        assert!(host_reaches(address, NETWORKED_AGENT_PORT).await, "vestad reaches the agent");
    }

    #[tokio::test]
    #[ignore = "requires Docker and internet (builds the guest network image)"]
    async fn a_guest_agent_with_a_proxy_is_held_by_the_same_filter() {
        let docker = test_docker();
        let agent = format!("guestnet-p-{}", std::process::id());
        let bridge = resolve_docker_bridge_gateway(&docker).await.expect("bridge");
        let vestad = std::net::TcpListener::bind((bridge, 0)).expect("bind");
        let other = std::net::TcpListener::bind((bridge, 0)).expect("bind");
        let gateway_port = vestad.local_addr().expect("addr").port();
        let other_port = other.local_addr().expect("addr").port();
        let proxy = Some("socks5://u:p@192.0.2.1:1080");
        let guest =
            NetworkedAgent::start_with_proxy(&docker, &agent, true, gateway_port, proxy).await;

        let refused = [bridge.to_string()];
        assert_only_the_gateway_port_and_the_internet(&guest, gateway_port, other_port, &refused).await;
        let tun = docker_exec(&guest.sidecar, &["/busybox", "ip", "link", "show", "tun0"]);
        assert!(tun.success, "sing-box runs beside the filter");
    }

    #[tokio::test]
    #[ignore = "requires Docker and internet (builds the guest network image)"]
    async fn a_guest_agent_whose_sidecar_died_has_no_network_until_the_filter_is_back() {
        let docker = test_docker();
        let agent = format!("guestnet-r-{}", std::process::id());
        let bridge = resolve_docker_bridge_gateway(&docker).await.expect("bridge");
        let vestad = std::net::TcpListener::bind((bridge, 0)).expect("bind");
        let other = std::net::TcpListener::bind((bridge, 0)).expect("bind");
        let gateway_port = vestad.local_addr().expect("addr").port();
        let other_port = other.local_addr().expect("addr").port();
        let guest = NetworkedAgent::start(&docker, &agent, true, gateway_port).await;
        assert!(!egress_repair_needed(&docker, &guest.cname, true).await, "healthy");

        docker_cleanup(&["kill", &guest.sidecar]);
        assert!(!guest.reaches(&bridge.to_string(), gateway_port), "no network at all");
        assert!(egress_repair_needed(&docker, &guest.cname, true).await);
        assert_ne!(
            container_status(&docker, &guest.sidecar).await,
            ContainerStatus::Running,
            "the check never opens an unfiltered namespace under a running agent"
        );
        docker_cleanup(&["restart", "-t", "0", &guest.cname]);
        assert_ne!(
            container_status(&docker, &guest.cname).await,
            ContainerStatus::Running,
            "Docker alone cannot bring the agent back"
        );

        assert!(start_container(&docker, &guest.cname).await.is_ok());
        assert!(guest.reaches(AGENT_BOX_HOST, gateway_port));
        assert!(!guest.reaches(&bridge.to_string(), other_port));
        assert!(!egress_repair_needed(&docker, &guest.cname, true).await, "repaired");
    }

    #[tokio::test]
    #[ignore = "requires Docker and internet (builds the guest network image)"]
    async fn a_guest_agent_that_went_down_with_its_sidecar_comes_back_only_when_it_should_run() {
        let docker = test_docker();
        let agent = format!("guestnet-o-{}", std::process::id());
        let guest = NetworkedAgent::start(&docker, &agent, true, 7001).await;

        // A restart of the Docker daemon leaves both down.
        docker_cleanup(&["kill", &guest.sidecar, &guest.cname]);
        assert!(!egress_repair_needed(&docker, &guest.cname, false).await, "the user stopped it");
        assert!(egress_repair_needed(&docker, &guest.cname, true).await);

        restart_into_sidecar(&docker, &agent, &guest.cname).await;
        assert_eq!(container_status(&docker, &guest.cname).await, ContainerStatus::Running);
        assert!(!egress_repair_needed(&docker, &guest.cname, true).await, "repaired");

        docker_cleanup(&["kill", &guest.cname]);
        assert!(
            !egress_repair_needed(&docker, &guest.cname, true).await,
            "an agent that went down alone stays down"
        );
    }

    #[tokio::test]
    #[ignore = "requires Docker and internet (builds the guest network image)"]
    async fn a_guest_agent_in_a_crash_loop_finds_no_gap_while_its_sidecar_restarts() {
        const SIDECAR_DEATHS: usize = 5;
        let docker = test_docker();
        let agent = format!("guestnet-l-{}", std::process::id());
        let bridge = resolve_docker_bridge_gateway(&docker).await.expect("bridge");
        let other = std::net::TcpListener::bind((bridge, 0)).expect("bind");
        other.set_nonblocking(true).expect("nonblocking");
        let other_port = other.local_addr().expect("addr").port();
        let guest = NetworkedAgent::start(&docker, &agent, true, 7001).await;
        let connect = format!("timeout 1 bash -c '</dev/tcp/{bridge}/{other_port}'");
        std::fs::write(
            guest.env_config.agents_dir.join(format!("{agent}.env")),
            format!("{connect} || true; echo tried; exit 1\n"),
        )
        .expect("replace the agent's command");

        for _ in 0..SIDECAR_DEATHS {
            docker_cleanup(&["kill", &guest.sidecar]);
            start_container(&docker, &guest.cname).await.ok();
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
        let logs = std::process::Command::new("docker")
            .args(["logs", &guest.cname])
            .output()
            .expect("docker logs runs");
        let tries = String::from_utf8_lossy(&logs.stdout).matches("tried").count();
        assert!(tries >= SIDECAR_DEATHS, "the agent ran on each fresh sidecar: {tries}");
        assert!(other.accept().is_err(), "no attempt reached the host");
    }

    #[tokio::test]
    #[ignore = "requires Docker and internet (builds the guest network image)"]
    async fn a_running_filter_follows_the_addresses_of_the_host_and_the_agent_has_its_limits() {
        const PUBLIC: std::net::Ipv4Addr = std::net::Ipv4Addr::new(1, 0, 0, 1);
        let docker = test_docker();
        let agent = format!("guestnet-h-{}", std::process::id());
        let guest = NetworkedAgent::start(&docker, &agent, true, 7001).await;
        assert!(guest.reaches(&PUBLIC.to_string(), 443));
        refuse_host_addresses(&guest.sidecar, &BTreeSet::from([PUBLIC])).await.expect("a new address");
        assert!(!guest.reaches(&PUBLIC.to_string(), 443));
        refuse_host_addresses(&guest.sidecar, &BTreeSet::new()).await.expect("no address");
        assert!(guest.reaches(&PUBLIC.to_string(), 443));

        let made = docker.inspect_container(&guest.cname, None).await.expect("inspect").host_config.expect("config");
        assert_eq!(made.pids_limit, Some(GUEST_PIDS_LIMIT));
        assert_eq!(made.memory, guest_memory_limit(&docker).await);
        assert!(made.memory.is_some_and(|limit| limit > 0));
    }

    #[tokio::test]
    #[ignore = "requires Docker and internet (builds the guest network image)"]
    async fn a_filter_that_does_not_load_leaves_no_sidecar_to_join() {
        let docker = test_docker();
        let agent = format!("guestnet-f-{}", std::process::id());
        let dir = tempfile::TempDir::new().expect("tempdir");
        let env_config = AgentEnvConfig {
            guest_mode: true,
            ..egress_env_config(&dir)
        };
        let _net_cleanup = TestNetwork {
            name: agent_network_name(&agent),
        };
        let sidecar = crate::egress::sidecar_name(&agent);
        let _sidecar_cleanup = scopeguard_remove(&sidecar);
        let layout = SidecarLayout {
            image: crate::egress_net::guest_image_tag(),
            command: crate::guest_net::filtered_command(
                "table inet guest { nonsense }\n",
                &["sleep".to_string(), "infinity".to_string()],
            ),
        };
        let result = ensure_sidecar(&docker, &env_config, &agent, layout, None, None).await;
        assert!(result.is_err());
        assert_ne!(container_status(&docker, &sidecar).await, ContainerStatus::Running);
    }

    #[tokio::test]
    #[ignore = "requires Docker and internet (builds the guest network image)"]
    async fn the_network_layout_drifts_when_guest_mode_or_the_gateway_port_changes() {
        let docker = test_docker();
        let agent = format!("guestnet-d-{}", std::process::id());
        let guest = NetworkedAgent::start(&docker, &agent, true, 7001).await;
        let info = docker.inspect_container(&guest.cname, None).await.expect("inspect");
        let actual = info.host_config.and_then(|host| host.network_mode).expect("mode");
        let on = guest.env_config.clone();
        assert_eq!(expected_network_mode(&docker, &on, &agent).await, actual);

        let moved = AgentEnvConfig { vestad_port: 7002, ..on.clone() };
        assert_ne!(expected_network_mode(&docker, &moved, &agent).await, actual);
        let off = AgentEnvConfig { guest_mode: false, ..on };
        assert_eq!(
            expected_network_mode(&docker, &off, &agent).await,
            agent_network_name(&agent)
        );
    }

    /// Regression for the fix that has `repair_egress_drift`'s spawned task re-check under the
    /// agent's write lock: the recheck is only safe because a not-running agent reads as
    /// not-needing-repair, so a user's stop that lands first is never undone by it. This pins
    /// that branch directly (a not-yet-started agent takes the same `running != Some(true)` path
    /// a freshly stopped one does); `a_proxied_agent_through_its_whole_life` in
    /// `tests/server/egress.rs` still covers the drifted-and-running repair happy path end to end.
    #[tokio::test]
    #[ignore = "requires Docker and internet (downloads sing-box)"]
    async fn egress_repair_needed_is_false_for_a_not_running_agent() {
        let docker = test_docker();
        let agent = format!("egress-repair-{}", std::process::id());
        let _net_cleanup = TestNetwork {
            name: agent_network_name(&agent),
        };
        let _tc = TestContainer::for_agent(&agent);
        let dir = tempfile::TempDir::new().expect("tempdir");
        let env_config = egress_env_config(&dir);
        let proxy = crate::egress::ProxyUrl::parse("socks5://u:p@192.0.2.1:1080").expect("parse");
        crate::egress::save_proxy(&env_config.agents_dir, &agent, &proxy).expect("save");
        let sidecar = crate::egress::sidecar_name(&agent);
        let _sidecar_cleanup = scopeguard_remove(&sidecar);
        let cname = container_name(&agent);
        create_container(
            &docker,
            &env_config,
            ContainerSpec {
                cname: &cname,
                image: &test_agent_image(),
                port: 1,
                agent_name: &agent,
                user_mounts: &[],
            },
        )
        .await
        .expect("create");

        // The sidecar (created and started as part of `create_container`) restarts on its own,
        // giving it a fresh namespace and a `started_at` newer than the agent's: the drift
        // `egress_repair_needed` exists to detect once an agent is actually running.
        docker
            .restart_container(&sidecar, None::<RestartContainerOptions>)
            .await
            .expect("restart sidecar");

        // The agent was never started, so it fails the same `running != Some(true)` check a
        // user's stop racing the repair relies on: this must be false despite the sidecar drift.
        assert!(
            !egress_repair_needed(&docker, &cname, true).await,
            "a not-running agent must never be reported as needing the repair restart"
        );
    }

    #[tokio::test]
    #[ignore = "requires Docker and internet (downloads sing-box)"]
    async fn create_container_without_a_proxy_removes_a_leftover_sidecar() {
        let docker = test_docker();
        let agent = format!("egress-clear-{}", std::process::id());
        let _net_cleanup = TestNetwork {
            name: agent_network_name(&agent),
        };
        let _tc = TestContainer::for_agent(&agent);
        let dir = tempfile::TempDir::new().expect("tempdir");
        let env_config = egress_env_config(&dir);
        let proxy = crate::egress::ProxyUrl::parse("socks5://u:p@192.0.2.1:1080").expect("parse");
        crate::egress::save_proxy(&env_config.agents_dir, &agent, &proxy).expect("save");
        let sidecar = crate::egress::sidecar_name(&agent);
        let _sidecar_cleanup = scopeguard_remove(&sidecar);
        let cname = container_name(&agent);
        let image = test_agent_image();
        let spec = || ContainerSpec {
            cname: &cname,
            image: &image,
            port: 1,
            agent_name: &agent,
            user_mounts: &[],
        };
        create_container(&docker, &env_config, spec())
            .await
            .expect("create proxied");
        remove_container_force(&docker, &cname)
            .await
            .expect("remove agent");
        crate::egress::delete_proxy(&env_config.agents_dir, &agent);

        create_container(&docker, &env_config, spec())
            .await
            .expect("create plain");
        assert_eq!(
            container_status(&docker, &sidecar).await,
            ContainerStatus::NotFound
        );
        assert!(!env_config
            .agents_dir
            .join(format!("{agent}.egress.json"))
            .exists());
        let agent_host = docker
            .inspect_container(&cname, None)
            .await
            .expect("agent")
            .host_config
            .expect("hc");
        assert_eq!(agent_host.network_mode, Some(agent_network_name(&agent)));
    }

    #[tokio::test]
    #[ignore = "requires Docker and internet (downloads sing-box)"]
    async fn a_freshly_created_proxied_agent_needs_no_rebuild() {
        let docker = test_docker();
        let agent = format!("egress-drift-{}", std::process::id());
        let _net_cleanup = TestNetwork {
            name: agent_network_name(&agent),
        };
        let _tc = TestContainer::for_agent(&agent);
        let dir = tempfile::TempDir::new().expect("tempdir");
        let env_config = egress_env_config(&dir);
        let proxy = crate::egress::ProxyUrl::parse("socks5://u:p@192.0.2.1:1080").expect("parse");
        crate::egress::save_proxy(&env_config.agents_dir, &agent, &proxy).expect("save");
        let sidecar = crate::egress::sidecar_name(&agent);
        let _sidecar_cleanup = scopeguard_remove(&sidecar);
        let cname = container_name(&agent);
        create_container(
            &docker,
            &env_config,
            ContainerSpec {
                cname: &cname,
                image: &test_agent_image(),
                port: 1,
                agent_name: &agent,
                user_mounts: &[],
            },
        )
        .await
        .expect("create");
        let info = docker
            .inspect_container(&cname, None)
            .await
            .expect("inspect");

        let expected = expected_network_mode(&docker, &env_config, &agent).await;
        assert!(
            !needs_rebuild(&cname, &expected, &info, &[], requests_gpu(&info)),
            "a correct proxied agent must not rebuild"
        );

        crate::egress::delete_proxy(&env_config.agents_dir, &agent);
        let expected = expected_network_mode(&docker, &env_config, &agent).await;
        assert!(
            needs_rebuild(&cname, &expected, &info, &[], requests_gpu(&info)),
            "a cleared proxy must rebuild"
        );

        crate::egress::save_proxy(&env_config.agents_dir, &agent, &proxy).expect("save");
        remove_container_force(&docker, &sidecar)
            .await
            .expect("remove sidecar");
        let expected = expected_network_mode(&docker, &env_config, &agent).await;
        assert!(
            needs_rebuild(&cname, &expected, &info, &[], requests_gpu(&info)),
            "a missing sidecar must rebuild"
        );
    }

    /// Regression test: `apply_egress_change` used to decide `needs_rebuild` from whether the
    /// agent's actual `network_mode` merely started with `container:`, true even when that
    /// container (its sidecar) no longer exists. A `Set` then skipped the rebuild and the disk
    /// guard and called `ensure_sidecar` directly, which tore down and replaced the sidecar the
    /// agent was joined to -- but the agent's `network_mode` is baked in at creation, so it stayed
    /// pointed at the dead id and could never start. The fix compares against the network mode
    /// `change` should actually leave the agent with (`network_mode_for`), so this now rebuilds.
    #[tokio::test]
    #[ignore = "requires Docker and internet (downloads sing-box)"]
    async fn set_after_a_missing_sidecar_rebuilds_instead_of_stranding_the_agent() {
        let docker = test_docker();
        let agent = format!("egress-missing-sidecar-{}", std::process::id());
        let _net_cleanup = TestNetwork {
            name: agent_network_name(&agent),
        };
        let _tc = TestContainer::for_agent(&agent);
        let dir = tempfile::TempDir::new().expect("tempdir");
        let env_config = egress_env_config(&dir);
        let proxy = crate::egress::ProxyUrl::parse("socks5://u:p@192.0.2.1:1080").expect("parse");
        crate::egress::save_proxy(&env_config.agents_dir, &agent, &proxy).expect("save");
        let sidecar = crate::egress::sidecar_name(&agent);
        let _sidecar_cleanup = scopeguard_remove(&sidecar);
        let cname = container_name(&agent);
        create_container(
            &docker,
            &env_config,
            ContainerSpec {
                cname: &cname,
                image: &test_agent_image(),
                port: 1,
                agent_name: &agent,
                user_mounts: &[],
            },
        )
        .await
        .expect("create");

        // The sidecar dies and its container is reaped (a pin bump has the same effect on
        // `current_sidecar_id`), leaving the agent's baked-in `network_mode` pointed at nothing.
        remove_container_force(&docker, &sidecar)
            .await
            .expect("remove sidecar");

        let tracker = RebuildTracker::default();
        apply_egress_change(
            &docker,
            &agent,
            &env_config,
            &[],
            &EgressChange::Set(proxy),
            &tracker,
        )
        .await
        .expect("apply");

        let agent_info = docker
            .inspect_container(&cname, None)
            .await
            .expect("agent");
        let network_mode = agent_info
            .host_config
            .expect("host config")
            .network_mode
            .expect("network mode");
        assert!(
            network_mode.starts_with(CONTAINER_NETWORK_PREFIX),
            "agent must be joined to a sidecar, got {network_mode}"
        );
        let sidecar_id = network_mode
            .strip_prefix(CONTAINER_NETWORK_PREFIX)
            .expect("prefix");
        let sidecar_info = docker
            .inspect_container(sidecar_id, None)
            .await
            .expect("the agent's claimed sidecar must actually exist");
        assert_eq!(sidecar_info.state.and_then(|s| s.running), Some(true));
    }

    /// `docker commit` copies an agent's labels onto the image a backup exports through, so the
    /// throwaway container created from it would wear `vesta.managed=true` and that agent's name
    /// unless the create overrides it. One left behind by a killed backup is what once shadowed a
    /// healthy container in the name-keyed roster and crash-looped it.
    #[tokio::test]
    #[ignore]
    async fn a_backup_export_container_never_enumerates_as_an_agent() {
        let docker = test_docker();
        let agent = format!("exporttmp-{}", std::process::id());
        let tc = TestContainer::for_agent(&agent);
        create_test_container_with_binds_async(
            &docker,
            &tc,
            Vec::new(),
            agent_container_cmd(),
            NETWORK_MODE,
            RESTART_POLICY,
        )
        .await;

        // What backup.rs builds: one commit image, and one throwaway container created from it.
        // The image is declared first so it is dropped last, since Docker refuses to remove an
        // image a container still references.
        let image = TestImage::new(&format!("backup-tmp-{agent}"));
        let temp = TestContainer::new(&format!("backup-tmp-{agent}"));
        let (repo, tag) = image.tag.split_once(':').expect("a test image tag");
        commit_container_to_image(&docker, &tc.name, repo, tag)
            .await
            .expect("commit the agent for export");
        create_plain_container(&docker, &image.tag, &temp.name)
            .await
            .expect("create the export container");

        // Docker merges the image's labels with the create's, and this is the assertion that the
        // create wins: the committed image carries `vesta.managed=true` from the agent it was made
        // from, and the export container built from it must still read false.
        let labels = docker
            .inspect_container(&temp.name, None)
            .await
            .expect("inspect the export container")
            .config
            .and_then(|config| config.labels)
            .unwrap_or_default();
        assert_eq!(
            labels.get(LABEL_MANAGED).map(String::as_str),
            Some("false"),
            "the export container must carry the managed label as false, got {labels:?}"
        );
        assert!(
            !list_managed_agents(&docker)
                .await
                .iter()
                .any(|found| found.cname == temp.name),
            "an export container must never enumerate as an agent"
        );
    }

    /// Docker's default address pool is finite; a network never removed on destroy sits
    /// claimed forever, and enough abandoned agents eventually exhaust it for every future
    /// create. destroy_agent must undo everything create_agent set up, not just the container.
    #[tokio::test]
    #[ignore]
    async fn destroy_agent_removes_its_network() {
        let docker = test_docker();
        let agent_name = format!("dnet-{}", std::process::id());
        let cname = container_name(&agent_name);
        docker_cleanup(&["rm", "-f", &cname]);
        let network_name = agent_network_name(&agent_name);
        let dir = tempfile::TempDir::new().expect("tempdir");
        let env_config = AgentEnvConfig {
            config_dir: dir.path().to_path_buf(),
            agents_dir: dir.path().to_path_buf(),
            vestad_port: 1,
            vestad_tunnel: None,
            vestad_lan_url: None,
            guest_mode: false,
        };
        let spec = ContainerSpec {
            cname: &cname,
            image: &test_agent_image(),
            port: 41996,
            agent_name: &agent_name,
            user_mounts: &[],
        };
        create_container(&docker, &env_config, spec)
            .await
            .expect("create");
        assert!(
            docker
                .inspect_network(&network_name, None)
                .await
                .is_ok(),
            "network should exist right after create"
        );

        destroy_agent(&docker, &agent_name, dir.path())
            .await
            .expect("destroy");

        assert!(
            docker.inspect_network(&network_name, None).await.is_err(),
            "network should be gone after destroy"
        );
    }

    /// Same finite-address-pool exposure as destroy: the renamed container attaches to a network
    /// keyed by the NEW name, so leaving the old name's behind leaks one slot per rename.
    #[tokio::test]
    #[ignore]
    async fn rename_agent_removes_the_old_names_network() {
        let docker = test_docker();
        let old_name = format!("rold-{}", std::process::id());
        let new_name = format!("rnew-{}", std::process::id());
        let old_cname = container_name(&old_name);
        let new_cname = container_name(&new_name);
        docker_cleanup(&["rm", "-f", &old_cname]);
        docker_cleanup(&["rm", "-f", &new_cname]);
        let _old_net = TestNetwork {
            name: agent_network_name(&old_name),
        };
        let _new_net = TestNetwork {
            name: agent_network_name(&new_name),
        };
        // rename tags its snapshot with a timestamp, so clean up by prefix rather than exact tag.
        let _snapshot = TestSnapshotPrefix {
            prefix: format!("vesta-rename:{old_name}-to-{new_name}_"),
        };
        let dir = tempfile::TempDir::new().expect("tempdir");
        let env_config = AgentEnvConfig {
            config_dir: dir.path().to_path_buf(),
            agents_dir: dir.path().to_path_buf(),
            vestad_port: 1,
            vestad_tunnel: None,
            vestad_lan_url: None,
            guest_mode: false,
        };
        create_container(
            &docker,
            &env_config,
            ContainerSpec {
                cname: &old_cname,
                image: &test_agent_image(),
                port: 41995,
                agent_name: &old_name,
                user_mounts: &[],
            },
        )
        .await
        .expect("create");

        rename_agent(&docker, &old_name, &new_name, &env_config, &[])
            .await
            .expect("rename");

        assert!(
            docker
                .inspect_network(&agent_network_name(&new_name), None)
                .await
                .is_ok(),
            "the renamed agent's own network should exist"
        );
        assert!(
            docker
                .inspect_network(&agent_network_name(&old_name), None)
                .await
                .is_err(),
            "the old name's network should be gone after rename"
        );
        docker_cleanup(&["rm", "-f", &new_cname]);
    }

    #[tokio::test]
    #[ignore]
    async fn resolve_bridge_ip_returns_the_containers_network_address() {
        let docker = test_docker();
        let tc = TestContainer::new("bridge-ip");
        let dir = tempfile::TempDir::new().expect("tempdir");
        let env_config = AgentEnvConfig {
            config_dir: dir.path().to_path_buf(),
            agents_dir: dir.path().to_path_buf(),
            vestad_port: 1,
            vestad_tunnel: None,
            vestad_lan_url: None,
            guest_mode: false,
        };
        let _net_cleanup = TestNetwork {
            name: agent_network_name(&tc.name),
        };

        let spec = ContainerSpec {
            cname: &tc.name,
            image: &test_agent_image(),
            port: 41998,
            agent_name: &tc.name,
            user_mounts: &[],
        };
        create_container(&docker, &env_config, spec)
            .await
            .expect("create");
        assert!(start_container(&docker, &tc.name).await.is_ok(), "start");

        let ip = resolve_bridge_ip(&docker, &tc.name, &tc.name)
            .await
            .expect("bridge ip resolved");
        assert_eq!(
            ip.split('.').count(),
            4,
            "expected an IPv4 dotted address, got {ip}"
        );
    }

    #[tokio::test]
    #[ignore]
    async fn resolve_bridge_ip_is_none_for_a_nonexistent_container() {
        let docker = test_docker();
        assert_eq!(
            resolve_bridge_ip(&docker, "vesta-no-such-container", "no-such-agent").await,
            None
        );
    }

    /// The direct behavioral proof that the cross-tenant port race is closed: two agents,
    /// each on their own network, bind the exact same port number with no collision, and
    /// vestad reaches both independently by their distinct bridge IPs.
    #[tokio::test]
    #[ignore]
    async fn two_agents_can_independently_use_the_same_port_number() {
        let docker = test_docker();
        let a = TestContainer::new("isolation-a");
        let b = TestContainer::new("isolation-b");
        let _net_a = TestNetwork {
            name: agent_network_name(&a.name),
        };
        let _net_b = TestNetwork {
            name: agent_network_name(&b.name),
        };

        const SHARED_PORT: u16 = 9500;
        for tc in [&a, &b] {
            let network = ensure_agent_network(&docker, &tc.name)
                .await
                .expect("ensure agent network");
            // A minimal, config-independent container that just stays running: the real agent
            // entrypoint would error out under this test's fake identity (no real VESTAD_PORT/
            // AGENT_TOKEN) and get recycled by the on-failure restart policy, which tears down
            // whatever was `docker exec`'d into the old process before this test can observe it.
            create_test_container_async(&docker, tc, &[], sleeping_test_container_cmd(), &network, "no")
                .await;
            assert!(start_container(&docker, &tc.name).await.is_ok(), "start");
            // Each binds the SAME port number inside its own namespace: no collision is
            // possible even though both listeners share a number, since the only way
            // that would matter is if the two containers shared a network, and they don't.
            // `docker exec -d` backgrounds the process inside the container and returns
            // immediately, so this doesn't block on the long-running server.
            let status = std::process::Command::new("docker")
                .args(["exec", "-d", &tc.name, "python3", "-m", "http.server"])
                .arg(SHARED_PORT.to_string())
                .status()
                .expect("failed to run docker exec -d");
            assert!(status.success(), "failed to start listener in {}", tc.name);
        }

        let ip_a = poll_for_bridge_ip(&docker, &a.name).await;
        let ip_b = poll_for_bridge_ip(&docker, &b.name).await;
        assert_ne!(ip_a, ip_b, "each agent must get a distinct bridge IP");

        assert!(
            wait_for_port(&ip_a, SHARED_PORT).await,
            "agent a's listener on port {SHARED_PORT} never became reachable at {ip_a}"
        );
        assert!(
            wait_for_port(&ip_b, SHARED_PORT).await,
            "agent b's listener on the SAME port {SHARED_PORT} never became reachable at {ip_b}, \
             proving the two agents did not collide"
        );
    }

    async fn poll_for_bridge_ip(docker: &Docker, cname: &str) -> String {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            if let Some(ip) = resolve_bridge_ip(docker, cname, cname).await {
                return ip;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "bridge IP for {cname} never resolved"
            );
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
    }

    async fn wait_for_port(host: &str, port: u16) -> bool {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            if tokio::net::TcpStream::connect((host, port)).await.is_ok() {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
        false
    }

    #[tokio::test]
    #[ignore]
    async fn ensure_agent_network_is_idempotent() {
        let docker = test_docker();
        let agent_name = format!("{TEST_PREFIX}-net-{}", std::process::id());
        let _cleanup = TestNetwork {
            name: agent_network_name(&agent_name),
        };

        let first = ensure_agent_network(&docker, &agent_name)
            .await
            .expect("first create");
        let second = ensure_agent_network(&docker, &agent_name)
            .await
            .expect("second create is a no-op, not an error");

        assert_eq!(first, second);
        assert_eq!(first, agent_network_name(&agent_name));
    }

    #[tokio::test]
    #[ignore]
    async fn resolve_docker_bridge_gateway_matches_the_default_networks_own_gateway() {
        let docker = test_docker();

        let gateway = resolve_docker_bridge_gateway(&docker)
            .await
            .expect("default bridge network always exists and has a gateway");

        let inspect_opts = InspectNetworkOptionsBuilder::default().build();
        let network = docker
            .inspect_network("bridge", Some(inspect_opts))
            .await
            .expect("inspect default bridge network");
        let expected: std::net::Ipv4Addr = network
            .ipam
            .expect("bridge network has ipam")
            .config
            .expect("bridge network has ipam config")
            .into_iter()
            .find_map(|c| c.gateway)
            .expect("bridge network has a gateway")
            .parse()
            .expect("gateway is a valid IPv4 address");

        assert_eq!(gateway, expected);
    }

    /// A minimal command for test containers that need to actually stay running (e.g. to
    /// `docker exec` into them and observe something afterward) rather than just successfully
    /// starting: the real agent entrypoint (`agent_container_cmd`) depends on a real identity
    /// (`VESTAD_PORT`/`AGENT_TOKEN`) and errors out under a fake one, and the on-failure restart
    /// policy then recycles the container's process, tearing down anything exec'd into the old
    /// one before a test can observe it. Reusable by any future test with the same need.
    fn sleeping_test_container_cmd() -> Vec<String> {
        vec!["sleep".into(), "infinity".into()]
    }

    async fn create_test_container_async(
        docker: &Docker,
        tc: &TestContainer,
        mounts: &[(&str, &str)],
        cmd: Vec<String>,
        network: &str,
        restart: &str,
    ) {
        let binds: Vec<String> = mounts
            .iter()
            .map(|(src, dst)| format!("{}:{}:ro,z", src, dst))
            .collect();
        create_test_container_with_binds_async(docker, tc, binds, cmd, network, restart).await;
    }

    /// Like `create_test_container_async`, but takes fully-assembled bind strings instead of
    /// hardcoding `:ro,z` — needed to exercise a writable grant via `crate::mounts::bind_string`.
    async fn create_test_container_with_binds_async(
        docker: &Docker,
        tc: &TestContainer,
        binds: Vec<String>,
        cmd: Vec<String>,
        network: &str,
        restart: &str,
    ) {
        create_test_container_with_binds_and_init_async(
            docker, tc, binds, cmd, network, restart, true,
        )
        .await;
    }

    async fn create_test_container_with_binds_and_init_async(
        docker: &Docker,
        tc: &TestContainer,
        binds: Vec<String>,
        cmd: Vec<String>,
        network: &str,
        restart: &str,
        init: bool,
    ) {
        let restart_policy = match restart {
            "on-failure" => bollard::models::RestartPolicyNameEnum::ON_FAILURE,
            "unless-stopped" => bollard::models::RestartPolicyNameEnum::UNLESS_STOPPED,
            "no" => bollard::models::RestartPolicyNameEnum::NO,
            "always" => bollard::models::RestartPolicyNameEnum::ALWAYS,
            _ => bollard::models::RestartPolicyNameEnum::NO,
        };

        let mut labels = HashMap::new();
        labels.insert("vesta.managed".to_string(), "true".to_string());

        let host_config = bollard::models::HostConfig {
            binds: Some(binds),
            network_mode: Some(network.to_string()),
            init: Some(init),
            restart_policy: Some(bollard::models::RestartPolicy {
                name: Some(restart_policy),
                ..Default::default()
            }),
            devices: Some(vec![bollard::models::DeviceMapping {
                path_on_host: Some("/dev/fuse".to_string()),
                path_in_container: Some("/dev/fuse".to_string()),
                cgroup_permissions: Some("rwm".to_string()),
            }]),
            cap_add: Some(vec!["SYS_ADMIN".to_string()]),
            ..Default::default()
        };

        let config = ContainerCreateBody {
            image: Some(test_agent_image()),
            tty: Some(true),
            labels: Some(labels),
            cmd: Some(cmd),
            host_config: Some(host_config),
            ..Default::default()
        };

        docker
            .create_container(
                Some(CreateContainerOptions {
                    name: Some(tc.name.clone()),
                    platform: String::new(),
                }),
                config,
            )
            .await
            .expect("failed to create test container");
    }

    #[tokio::test]
    #[ignore]
    async fn test_snapshot_roundtrip() {
        let docker = test_docker();
        let tc = TestContainer::new("snapshot-rt");
        let img = TestImage::new("snapshot-rt");

        create_test_container_async(
            &docker,
            &tc,
            &[],
            agent_container_cmd(),
            NETWORK_MODE,
            RESTART_POLICY,
        )
        .await;

        snapshot_container(&docker, &tc.name, &img.tag, &[])
            .await
            .expect("snapshot should succeed");

        // Verify image exists
        assert!(
            docker.inspect_image(&img.tag).await.is_ok(),
            "snapshot image should exist"
        );
    }

    /// The state a rebuild that died at [4/4] leaves behind: the old container removed, one or more
    /// snapshots on disk, and the agent's env file still present. Reconcile discovers agents by
    /// listing containers, so without resume this agent is invisible to every later boot and its
    /// snapshots are stranded for good.
    #[tokio::test]
    #[ignore]
    async fn interrupted_rebuild_resumes_from_its_newest_snapshot() {
        let docker = test_docker();
        let agent = format!("resume-{}", std::process::id());
        let tc = TestContainer::for_agent(&agent);
        // Two attempts' worth: the newest is the agent's filesystem, the older is superseded.
        let snapshots = TestSnapshots::new(&agent, &[1_785_000_000, 1_785_000_001]);
        let (older, newest) = (&snapshots.tags[0], &snapshots.tags[1]);

        let dir = tempfile::TempDir::new().expect("tempdir");
        let env_config = AgentEnvConfig {
            config_dir: dir.path().to_path_buf(),
            agents_dir: dir.path().to_path_buf(),
            vestad_port: 4111,
            vestad_tunnel: None,
            vestad_lan_url: None,
            guest_mode: false,
        };
        write_agent_env_file(&env_config, &agent, 45_999, "tok").expect("write env file");

        create_test_container_with_binds_async(
            &docker,
            &tc,
            Vec::new(),
            agent_container_cmd(),
            NETWORK_MODE,
            RESTART_POLICY,
        )
        .await;
        for tag in [older, newest] {
            snapshot_container(&docker, &tc.name, tag, &[])
                .await
                .expect("snapshot should succeed");
        }
        ensure_container_removed(&docker, &tc.name)
            .await
            .expect("remove should succeed");
        assert_eq!(
            container_status(&docker, &tc.name).await,
            ContainerStatus::NotFound,
            "precondition: the interrupted rebuild left no container"
        );

        resume_interrupted_rebuilds(&docker, &env_config, &|_| Vec::new()).await;

        assert_ne!(
            container_status(&docker, &tc.name).await,
            ContainerStatus::NotFound,
            "resume should have recreated the container the failed rebuild removed"
        );
        let raw = docker
            .inspect_container(&tc.name, None::<InspectContainerOptions>)
            .await
            .expect("inspect resumed container");
        assert_eq!(
            raw.config.and_then(|c| c.image).as_deref(),
            Some(newest.as_str()),
            "resume should build from the newest snapshot, not an earlier attempt"
        );
        assert!(
            docker.inspect_image(older).await.is_err(),
            "the superseded snapshot should be collected once the rebuild completes"
        );
        assert!(
            docker.inspect_image(newest).await.is_ok(),
            "the snapshot the resumed container runs on must be kept"
        );
    }

    /// The regression guard for the incident that produced this change: scanning every
    /// `vesta-rebuild` tag on a host that runs agents for several users read the others' snapshots
    /// as destroyed agents and force-removed them, untagging nine live images and deleting one
    /// outright. Another user's namespace must be invisible here.
    #[tokio::test]
    #[ignore]
    async fn another_users_snapshots_are_invisible() {
        let docker = test_docker();
        let agent = format!("foreign-{}", std::process::id());
        let tc = TestContainer::for_agent(&agent);
        let snapshots = TestSnapshots::foreign(&agent, &[1_785_000_000]);
        let foreign = &snapshots.tags[0];

        // No env file for this agent, which is what previously made it look destroyed.
        let dir = tempfile::TempDir::new().expect("tempdir");
        let env_config = AgentEnvConfig {
            config_dir: dir.path().to_path_buf(),
            agents_dir: dir.path().to_path_buf(),
            vestad_port: 4111,
            vestad_tunnel: None,
            vestad_lan_url: None,
            guest_mode: false,
        };

        create_test_container_with_binds_async(
            &docker,
            &tc,
            Vec::new(),
            agent_container_cmd(),
            NETWORK_MODE,
            RESTART_POLICY,
        )
        .await;
        snapshot_container(&docker, &tc.name, foreign, &[])
            .await
            .expect("snapshot should succeed");
        ensure_container_removed(&docker, &tc.name)
            .await
            .expect("remove should succeed");

        resume_interrupted_rebuilds(&docker, &env_config, &|_| Vec::new()).await;

        assert!(
            docker.inspect_image(foreign).await.is_ok(),
            "another user's snapshot must never be collected"
        );
        assert_eq!(
            container_status(&docker, &tc.name).await,
            ContainerStatus::NotFound,
            "another user's snapshot must never be used to create a container"
        );
    }

    /// Within this user's own namespace a missing env file does mean the agent was destroyed
    /// (`destroy_agent` deletes it), so its snapshots are collected rather than left forever.
    #[tokio::test]
    #[ignore]
    async fn destroyed_agents_snapshots_are_collected() {
        let docker = test_docker();
        let agent = format!("destroyed-{}", std::process::id());
        let tc = TestContainer::for_agent(&agent);
        let snapshots = TestSnapshots::new(&agent, &[1_785_000_000]);
        let orphan = &snapshots.tags[0];

        let dir = tempfile::TempDir::new().expect("tempdir");
        let env_config = AgentEnvConfig {
            config_dir: dir.path().to_path_buf(),
            agents_dir: dir.path().to_path_buf(),
            vestad_port: 4111,
            vestad_tunnel: None,
            vestad_lan_url: None,
            guest_mode: false,
        };

        create_test_container_with_binds_async(
            &docker,
            &tc,
            Vec::new(),
            agent_container_cmd(),
            NETWORK_MODE,
            RESTART_POLICY,
        )
        .await;
        snapshot_container(&docker, &tc.name, orphan, &[])
            .await
            .expect("snapshot should succeed");
        ensure_container_removed(&docker, &tc.name)
            .await
            .expect("remove should succeed");

        resume_interrupted_rebuilds(&docker, &env_config, &|_| Vec::new()).await;

        assert_eq!(
            container_status(&docker, &tc.name).await,
            ContainerStatus::NotFound,
            "a destroyed agent must not be recreated from a leftover snapshot"
        );
        assert!(
            docker.inspect_image(orphan).await.is_err(),
            "a destroyed agent's snapshot should be collected"
        );
    }

    #[tokio::test]
    #[ignore]
    async fn test_snapshot_with_changes() {
        let docker = test_docker();
        let tc = TestContainer::new("snapshot-labels");
        let img = TestImage::new("snapshot-labels");

        create_test_container_async(
            &docker,
            &tc,
            &[],
            agent_container_cmd(),
            NETWORK_MODE,
            RESTART_POLICY,
        )
        .await;

        let label = "LABEL test.marker=integration-test";
        snapshot_container(&docker, &tc.name, &img.tag, &[label])
            .await
            .expect("snapshot with changes should succeed");

        // Verify label was applied
        let info = docker
            .inspect_image(&img.tag)
            .await
            .expect("image should exist");
        let labels = info.config.as_ref().and_then(|c| c.labels.as_ref());
        let marker = labels
            .and_then(|l| l.get("test.marker"))
            .map(|s| s.as_str());
        assert_eq!(marker, Some("integration-test"));
    }

    #[tokio::test]
    #[ignore]
    async fn test_snapshot_nonexistent_container() {
        let docker = test_docker();
        let result = snapshot_container(
            &docker,
            "vesta-nonexistent-container-xyz",
            "vesta-test:garbage",
            &[],
        )
        .await;
        assert!(
            result.is_err(),
            "snapshot of nonexistent container should fail"
        );
        remove_image(&docker, "vesta-test:garbage").await.ok();
    }

    #[tokio::test]
    #[ignore]
    async fn test_needs_rebuild_false_on_fresh_container() {
        let docker = test_docker();
        let tc = TestContainer::new("rebuild-fresh");
        let env_file = tempfile::NamedTempFile::new().expect("tempfile");
        std::fs::write(env_file.path(), "export WS_PORT=12345\n").unwrap();
        let core_dir = temp_core_mount();
        let upstream_dir = tempfile::TempDir::new().expect("tempdir");
        let mounts = [
            (env_file.path().to_str().unwrap(), MOUNT_DESTS[0]),
            (core_dir.path().to_str().unwrap(), CORE_MOUNT_DEST),
            (upstream_dir.path().to_str().unwrap(), UPSTREAM_MOUNT_DEST),
        ];
        let _net_cleanup = TestNetwork {
            name: agent_network_name(&tc.name),
        };

        create_test_container_async(
            &docker,
            &tc,
            &mounts,
            agent_container_cmd(),
            &agent_network_name(&tc.name),
            RESTART_POLICY,
        )
        .await;

        assert!(
            !inspect_then_needs_rebuild(&docker, &tc.name, &[]).await,
            "fresh container should NOT need rebuild"
        );
    }

    #[tokio::test]
    #[ignore]
    async fn test_needs_rebuild_true_when_gpu_passthrough_no_longer_matches_the_host() {
        let docker = test_docker();
        let tc = TestContainer::new("rebuild-gpu");
        let env_file = tempfile::NamedTempFile::new().expect("tempfile");
        std::fs::write(env_file.path(), "export WS_PORT=12345\n").unwrap();
        let core_dir = temp_core_mount();
        let upstream_dir = tempfile::TempDir::new().expect("tempdir");
        let mounts = [
            (env_file.path().to_str().unwrap(), MOUNT_DESTS[0]),
            (core_dir.path().to_str().unwrap(), CORE_MOUNT_DEST),
            (upstream_dir.path().to_str().unwrap(), UPSTREAM_MOUNT_DEST),
        ];
        let _net_cleanup = TestNetwork {
            name: agent_network_name(&tc.name),
        };

        create_test_container_async(
            &docker,
            &tc,
            &mounts,
            agent_container_cmd(),
            &agent_network_name(&tc.name),
            RESTART_POLICY,
        )
        .await;

        let info = docker
            .inspect_container(&tc.name, None)
            .await
            .expect("inspect");
        let network = agent_network_name(&tc.name);
        assert!(
            !requests_gpu(&info),
            "the test container is created without a GPU request"
        );
        assert!(
            !needs_rebuild(&tc.name, &network, &info, &[], false),
            "no request on a host without a usable GPU should NOT need rebuild"
        );
        assert!(
            needs_rebuild(&tc.name, &network, &info, &[], true),
            "no request on a host whose GPU is usable should need rebuild"
        );
    }

    #[tokio::test]
    #[ignore]
    async fn test_needs_rebuild_true_when_docker_init_is_disabled() {
        let docker = test_docker();
        let tc = TestContainer::new("rebuild-init");
        let env_file = tempfile::NamedTempFile::new().expect("tempfile");
        std::fs::write(env_file.path(), "export WS_PORT=12345\n").unwrap();
        let core_dir = temp_core_mount();
        let upstream_dir = tempfile::TempDir::new().expect("tempdir");
        let binds = vec![
            format!(
                "{}:{}:ro,z",
                env_file.path().to_str().unwrap(),
                MOUNT_DESTS[0]
            ),
            format!(
                "{}:{}:ro,z",
                core_dir.path().to_str().unwrap(),
                CORE_MOUNT_DEST
            ),
            format!(
                "{}:{}:ro,z",
                upstream_dir.path().to_str().unwrap(),
                UPSTREAM_MOUNT_DEST
            ),
        ];
        let _net_cleanup = TestNetwork {
            name: agent_network_name(&tc.name),
        };

        create_test_container_with_binds_and_init_async(
            &docker,
            &tc,
            binds,
            agent_container_cmd(),
            &agent_network_name(&tc.name),
            RESTART_POLICY,
            false,
        )
        .await;

        assert!(
            inspect_then_needs_rebuild(&docker, &tc.name, &[]).await,
            "a legacy container without Docker init SHOULD need rebuild"
        );
    }

    #[tokio::test]
    #[ignore]
    async fn test_needs_rebuild_true_when_upstream_mount_missing() {
        // The mount added by the upstream rename: its absence is exactly what converges
        // the fleet's pre-rename containers via reconcile's rebuild path.
        let docker = test_docker();
        let tc = TestContainer::new("rebuild-upstream");
        let env_file = tempfile::NamedTempFile::new().expect("tempfile");
        std::fs::write(env_file.path(), "export WS_PORT=12345\n").unwrap();
        let core_dir = temp_core_mount();
        let env_mount = (env_file.path().to_str().unwrap(), MOUNT_DESTS[0]);
        let core_mount = (core_dir.path().to_str().unwrap(), CORE_MOUNT_DEST);

        create_test_container_async(
            &docker,
            &tc,
            &[env_mount, core_mount],
            agent_container_cmd(),
            NETWORK_MODE,
            RESTART_POLICY,
        )
        .await;

        assert!(
            inspect_then_needs_rebuild(&docker, &tc.name, &[]).await,
            "container without the upstream mount SHOULD need rebuild"
        );
    }

    #[tokio::test]
    #[ignore]
    async fn test_needs_rebuild_false_with_all_mounts() {
        let docker = test_docker();
        let tc = TestContainer::new("rebuild-mounts");
        let env_file = tempfile::NamedTempFile::new().expect("tempfile");
        std::fs::write(env_file.path(), "export WS_PORT=12345\n").unwrap();

        let code_dir = tempfile::TempDir::new().expect("tempdir");
        std::fs::create_dir_all(code_dir.path().join("core")).unwrap();
        std::fs::write(code_dir.path().join("core").join("pyproject.toml"), "").unwrap();
        std::fs::write(code_dir.path().join("core").join("uv.lock"), "").unwrap();

        let src_core = code_dir.path().join("core");

        let upstream_dir = tempfile::TempDir::new().expect("tempdir");
        let mounts = [
            (env_file.path().to_str().unwrap(), MOUNT_DESTS[0]),
            (src_core.to_str().unwrap(), MOUNT_DESTS[1]),
            (upstream_dir.path().to_str().unwrap(), UPSTREAM_MOUNT_DEST),
        ];
        let _net_cleanup = TestNetwork {
            name: agent_network_name(&tc.name),
        };

        create_test_container_async(
            &docker,
            &tc,
            &mounts,
            agent_container_cmd(),
            &agent_network_name(&tc.name),
            RESTART_POLICY,
        )
        .await;

        assert!(
            !inspect_then_needs_rebuild(&docker, &tc.name, &[]).await,
            "container with all mounts should NOT need rebuild"
        );
    }

    #[tokio::test]
    #[ignore]
    async fn test_needs_rebuild_true_on_wrong_cmd() {
        let docker = test_docker();
        let tc = TestContainer::new("rebuild-cmd");
        let env_file = tempfile::NamedTempFile::new().expect("tempfile");
        std::fs::write(env_file.path(), "export WS_PORT=12345\n").unwrap();
        let core_dir = temp_core_mount();
        let upstream_dir = tempfile::TempDir::new().expect("tempdir");
        let mounts = [
            (env_file.path().to_str().unwrap(), MOUNT_DESTS[0]),
            (core_dir.path().to_str().unwrap(), CORE_MOUNT_DEST),
            (upstream_dir.path().to_str().unwrap(), UPSTREAM_MOUNT_DEST),
        ];

        create_test_container_async(
            &docker,
            &tc,
            &mounts,
            vec!["sh".into(), "-c".into(), "echo wrong".into()],
            NETWORK_MODE,
            RESTART_POLICY,
        )
        .await;

        assert!(
            inspect_then_needs_rebuild(&docker, &tc.name, &[]).await,
            "container with wrong cmd SHOULD need rebuild"
        );
    }

    #[tokio::test]
    #[ignore]
    async fn test_needs_rebuild_true_on_missing_mount() {
        let docker = test_docker();
        let tc = TestContainer::new("rebuild-nomount");

        create_test_container_async(
            &docker,
            &tc,
            &[],
            agent_container_cmd(),
            NETWORK_MODE,
            RESTART_POLICY,
        )
        .await;

        assert!(
            inspect_then_needs_rebuild(&docker, &tc.name, &[]).await,
            "container without env mount SHOULD need rebuild"
        );
    }

    #[tokio::test]
    #[ignore]
    async fn test_needs_rebuild_true_on_missing_core_mount() {
        let docker = test_docker();
        let tc = TestContainer::new("rebuild-nocode");
        let env_file = tempfile::NamedTempFile::new().expect("tempfile");
        std::fs::write(env_file.path(), "export WS_PORT=12345\n").unwrap();
        let upstream_dir = tempfile::TempDir::new().expect("tempdir");
        let mounts = [
            (env_file.path().to_str().unwrap(), MOUNT_DESTS[0]),
            (upstream_dir.path().to_str().unwrap(), UPSTREAM_MOUNT_DEST),
        ];

        create_test_container_async(
            &docker,
            &tc,
            &mounts,
            agent_container_cmd(),
            NETWORK_MODE,
            RESTART_POLICY,
        )
        .await;

        assert!(
            inspect_then_needs_rebuild(&docker, &tc.name, &[]).await,
            "missing core code mount SHOULD trigger rebuild"
        );
    }

    #[tokio::test]
    #[ignore]
    async fn test_needs_rebuild_true_on_wrong_network() {
        let docker = test_docker();
        let tc = TestContainer::new("rebuild-net");
        let env_file = tempfile::NamedTempFile::new().expect("tempfile");
        std::fs::write(env_file.path(), "export WS_PORT=12345\n").unwrap();
        let core_dir = temp_core_mount();
        let upstream_dir = tempfile::TempDir::new().expect("tempdir");
        let mounts = [
            (env_file.path().to_str().unwrap(), MOUNT_DESTS[0]),
            (core_dir.path().to_str().unwrap(), CORE_MOUNT_DEST),
            (upstream_dir.path().to_str().unwrap(), UPSTREAM_MOUNT_DEST),
        ];

        create_test_container_async(
            &docker,
            &tc,
            &mounts,
            agent_container_cmd(),
            "bridge",
            RESTART_POLICY,
        )
        .await;

        assert!(
            inspect_then_needs_rebuild(&docker, &tc.name, &[]).await,
            "container with wrong network SHOULD need rebuild"
        );
    }

    #[tokio::test]
    #[ignore]
    async fn test_restart_policy_is_not_a_rebuild_trigger_and_reconciles_in_place() {
        // The restart policy is reconciled in place (docker update, no snapshot): a legacy
        // unless-stopped container must NOT need a rebuild, and ensure_on_failure_policy must flip
        // it to on-failure live. (Old behavior treated a policy mismatch as a rebuild trigger.)
        let docker = test_docker();
        let tc = TestContainer::new("rebuild-restart");
        let env_file = tempfile::NamedTempFile::new().expect("tempfile");
        std::fs::write(env_file.path(), "export WS_PORT=12345\n").unwrap();
        let core_dir = temp_core_mount();
        let upstream_dir = tempfile::TempDir::new().expect("tempdir");
        let mounts = [
            (env_file.path().to_str().unwrap(), MOUNT_DESTS[0]),
            (core_dir.path().to_str().unwrap(), CORE_MOUNT_DEST),
            (upstream_dir.path().to_str().unwrap(), UPSTREAM_MOUNT_DEST),
        ];
        let _net_cleanup = TestNetwork {
            name: agent_network_name(&tc.name),
        };

        create_test_container_async(
            &docker,
            &tc,
            &mounts,
            agent_container_cmd(),
            &agent_network_name(&tc.name),
            "unless-stopped",
        )
        .await;

        assert!(
            !inspect_then_needs_rebuild(&docker, &tc.name, &[]).await,
            "a policy mismatch must NOT trigger a rebuild — it's reconciled in place"
        );
        assert_eq!(
            container_restart_policy(&docker, &tc.name).await,
            "unless-stopped"
        );
        ensure_on_failure_policy(&docker, &tc.name)
            .await
            .expect("update policy in place");
        assert_eq!(
            container_restart_policy(&docker, &tc.name).await,
            "on-failure",
            "policy reconciled to on-failure without a rebuild"
        );
    }

    #[tokio::test]
    #[ignore]
    async fn test_needs_rebuild_false_after_snapshot_rebuild() {
        let docker = test_docker();
        let tc = TestContainer::new("rebuild-full");
        let img = TestImage::new("rebuild-full");
        let env_file = tempfile::NamedTempFile::new().expect("tempfile");
        std::fs::write(env_file.path(), "export WS_PORT=12345\n").unwrap();
        let core_dir = temp_core_mount();
        let upstream_dir = tempfile::TempDir::new().expect("tempdir");
        let mounts = [
            (env_file.path().to_str().unwrap(), MOUNT_DESTS[0]),
            (core_dir.path().to_str().unwrap(), CORE_MOUNT_DEST),
            (upstream_dir.path().to_str().unwrap(), UPSTREAM_MOUNT_DEST),
        ];
        let _net_cleanup = TestNetwork {
            name: agent_network_name(&tc.name),
        };

        // Create with wrong network to force rebuild
        create_test_container_async(
            &docker,
            &tc,
            &mounts,
            agent_container_cmd(),
            "bridge",
            RESTART_POLICY,
        )
        .await;
        assert!(
            inspect_then_needs_rebuild(&docker, &tc.name, &[]).await,
            "precondition: should need rebuild"
        );

        // Snapshot
        snapshot_container(&docker, &tc.name, &img.tag, &[])
            .await
            .expect("snapshot should succeed");

        // Remove old, create new from snapshot with correct config
        remove_container_force(&docker, &tc.name).await.ok();
        create_test_container_async(
            &docker,
            &tc,
            &mounts,
            agent_container_cmd(),
            &agent_network_name(&tc.name),
            RESTART_POLICY,
        )
        .await;

        assert!(
            !inspect_then_needs_rebuild(&docker, &tc.name, &[]).await,
            "rebuilt container should NOT need rebuild"
        );
    }

    #[tokio::test]
    #[ignore]
    async fn ensure_container_removed_removes_and_is_idempotent() {
        let docker = test_docker();
        let tc = TestContainer::new("ensure-removed");
        let env_file = tempfile::NamedTempFile::new().expect("tempfile");
        std::fs::write(env_file.path(), "export WS_PORT=12345\n").unwrap();
        let env_mount = (env_file.path().to_str().unwrap(), MOUNT_DESTS[0]);
        create_test_container_async(
            &docker,
            &tc,
            &[env_mount],
            agent_container_cmd(),
            NETWORK_MODE,
            RESTART_POLICY,
        )
        .await;
        assert_ne!(
            container_status(&docker, &tc.name).await,
            ContainerStatus::NotFound,
            "precondition: container exists"
        );

        ensure_container_removed(&docker, &tc.name)
            .await
            .expect("removes a present container");
        assert_eq!(
            container_status(&docker, &tc.name).await,
            ContainerStatus::NotFound,
            "container must be gone after ensure_container_removed"
        );

        // Idempotent: the name is free, which is exactly what rebuild_agent's create depends on.
        ensure_container_removed(&docker, &tc.name)
            .await
            .expect("no-op when already absent");
    }

    // Bound on retries while the container's `mkdir` races its start (200ms apart).
    const RENAME_NOTIF_DROP_TRIES: usize = 25;

    #[tokio::test]
    #[ignore]
    async fn drop_rename_notification_writes_payload_into_container() {
        let docker = test_docker();
        let agent_name = format!("rename-notif-{}", std::process::id());
        let cname = container_name(&agent_name);
        // Explicit name so it matches container_name(agent_name); Drop still cleans up.
        let tc = TestContainer {
            name: cname.clone(),
        };
        docker_cleanup(&["rm", "-f", &cname]);

        // A bare sleeper that owns the notifications dir but never runs the agent's
        // monitor loop, so nothing deletes the dropped file out from under us. This
        // is what makes the assertion deterministic, unlike driving it through a
        // started agent that races to consume and unlink the notification.
        let cmd = vec![
            "sh".to_string(),
            "-c".to_string(),
            "mkdir -p /root/agent/notifications && sleep 600".to_string(),
        ];
        create_test_container_async(&docker, &tc, &[], cmd, NETWORK_MODE, RESTART_POLICY).await;
        assert!(
            start_container(&docker, &cname).await.is_ok(),
            "test container should start"
        );

        // mkdir runs asynchronously after start; retry the drop until the dir exists.
        let mut file_name = None;
        for _ in 0..RENAME_NOTIF_DROP_TRIES {
            match crate::agent_notification::drop(
                &docker,
                &agent_name,
                &crate::agent_notification::rename("old-name", &agent_name),
            )
            .await
            {
                Ok(name) => {
                    file_name = Some(name);
                    break;
                }
                Err(_) => tokio::time::sleep(std::time::Duration::from_millis(200)).await,
            }
        }
        let file_name = file_name.expect("notification should drop once the dir exists");

        let body = download_from_container(
            &docker,
            &cname,
            &format!("/root/agent/notifications/{file_name}"),
        )
        .await
        .expect("dropped notification file should be readable");
        let payload: serde_json::Value =
            serde_json::from_str(&body).expect("notification is valid json");
        assert_eq!(payload["source"], "vestad");
        assert_eq!(payload["type"], "rename");
        assert_eq!(payload["interrupt"], true);
        assert_eq!(payload["old_name"], "old-name");
        assert_eq!(payload["new_name"], agent_name);
    }

    #[tokio::test]
    #[ignore]
    async fn drop_presence_notification_writes_payload_into_container() {
        let docker = test_docker();
        let agent_name = format!("presence-notif-{}", std::process::id());
        let cname = container_name(&agent_name);
        // Explicit name so it matches container_name(agent_name); Drop still cleans up.
        let tc = TestContainer {
            name: cname.clone(),
        };
        docker_cleanup(&["rm", "-f", &cname]);

        // A bare sleeper that owns the notifications dir but never runs the agent's
        // monitor loop, so nothing deletes the dropped file out from under us.
        let cmd = vec![
            "sh".to_string(),
            "-c".to_string(),
            "mkdir -p /root/agent/notifications && sleep 600".to_string(),
        ];
        create_test_container_async(&docker, &tc, &[], cmd, NETWORK_MODE, RESTART_POLICY).await;
        assert!(
            start_container(&docker, &cname).await.is_ok(),
            "test container should start"
        );

        // mkdir runs asynchronously after start; retry the drop until the dir exists.
        let mut file_name = None;
        for _ in 0..RENAME_NOTIF_DROP_TRIES {
            match crate::agent_notification::drop(
                &docker,
                &agent_name,
                &crate::agent_notification::user_presence(crate::types::ClientKind::Mobile),
            )
            .await
            {
                Ok(name) => {
                    file_name = Some(name);
                    break;
                }
                Err(_) => tokio::time::sleep(std::time::Duration::from_millis(200)).await,
            }
        }
        let file_name = file_name.expect("presence notification should drop once the dir exists");

        let body = download_from_container(
            &docker,
            &cname,
            &format!("/root/agent/notifications/{file_name}"),
        )
        .await
        .expect("dropped notification file should be readable");
        let payload: serde_json::Value =
            serde_json::from_str(&body).expect("notification is valid json");
        assert_eq!(payload["source"], "vestad");
        assert_eq!(payload["type"], "user-presence");
        assert_eq!(payload["interrupt"], false);
        assert_eq!(
            payload["message"],
            "the user just opened your page on Vesta Mobile App and is here now."
        );
    }

    /// Result of a `docker exec` invocation against a running test container.
    struct ExecResult {
        success: bool,
        stdout: String,
    }

    /// Run `docker exec <cname> <args>` via the CLI (same idiom as `docker_cleanup`) and
    /// capture the outcome for assertions.
    fn docker_exec(cname: &str, args: &[&str]) -> ExecResult {
        let output = std::process::Command::new("docker")
            .arg("exec")
            .arg(cname)
            .args(args)
            .output()
            .expect("failed to run docker exec");
        ExecResult {
            success: output.status.success(),
            stdout: String::from_utf8_lossy(&output.stdout).trim().to_string(),
        }
    }

    #[tokio::test]
    #[ignore]
    async fn granted_host_path_readable_writable_removable_in_container() {
        let docker = test_docker();

        // A host tempdir with one file, mirrored 1:1 into the container (matches
        // validate_mount's default of using the canonicalized host path as the container path).
        let host_dir = std::env::temp_dir().join(format!("vesta-grant-{}", std::process::id()));
        std::fs::create_dir_all(&host_dir).expect("create host grant dir");
        let _host_dir_guard = TestHostDir {
            path: host_dir.clone(),
        };
        std::fs::write(host_dir.join("hello.txt"), "hi").expect("write hello.txt");
        let host_path = host_dir
            .to_str()
            .expect("host grant path is utf8")
            .to_string();
        let container_path = host_path.clone();
        let hello_path = format!("{container_path}/hello.txt");
        let new_file_path = format!("{container_path}/new.txt");
        let cmd = vec!["sleep".to_string(), "300".to_string()];

        // Step 1: read-only grant. Built via the real production `bind_string`, not a
        // hand-written bind spec, so the test exercises our actual mount assembly.
        let ro_mount = crate::mounts::HostMount {
            host_path: host_path.clone(),
            container_path: container_path.clone(),
            writable: false,
        };
        let tc_ro = TestContainer::new("grant-ro");
        create_test_container_with_binds_async(
            &docker,
            &tc_ro,
            vec![crate::mounts::bind_string(&ro_mount)],
            cmd.clone(),
            NETWORK_MODE,
            RESTART_POLICY,
        )
        .await;
        assert!(
            start_container(&docker, &tc_ro.name).await.is_ok(),
            "read-only grant container should start"
        );

        let read = docker_exec(&tc_ro.name, &["cat", &hello_path]);
        assert!(read.success, "cat of granted file should succeed");
        assert_eq!(
            read.stdout, "hi",
            "granted host file must be readable inside the container"
        );

        let blocked_write = docker_exec(
            &tc_ro.name,
            &["sh", "-c", &format!("echo x > {new_file_path}")],
        );
        assert!(
            !blocked_write.success,
            "a read-only grant must block writes inside the container"
        );

        // Step 2: the same mount, but writable: true -> the write now succeeds.
        let rw_mount = crate::mounts::HostMount {
            host_path: host_path.clone(),
            container_path: container_path.clone(),
            writable: true,
        };
        let tc_rw = TestContainer::new("grant-rw");
        create_test_container_with_binds_async(
            &docker,
            &tc_rw,
            vec![crate::mounts::bind_string(&rw_mount)],
            cmd.clone(),
            NETWORK_MODE,
            RESTART_POLICY,
        )
        .await;
        assert!(
            start_container(&docker, &tc_rw.name).await.is_ok(),
            "writable grant container should start"
        );

        let allowed_write = docker_exec(
            &tc_rw.name,
            &["sh", "-c", &format!("echo x > {new_file_path}")],
        );
        assert!(
            allowed_write.success,
            "a writable grant must allow writes inside the container"
        );

        // Step 3: no user mount at all -> the path is absent inside the container (the grant,
        // not the host directory, controls visibility).
        let tc_none = TestContainer::new("grant-none");
        create_test_container_async(&docker, &tc_none, &[], cmd, NETWORK_MODE, RESTART_POLICY)
            .await;
        assert!(
            start_container(&docker, &tc_none.name).await.is_ok(),
            "no-grant container should start"
        );

        let missing = docker_exec(&tc_none.name, &["test", "-f", &hello_path]);
        assert!(
            !missing.success,
            "without a grant, the host path must not appear inside the container"
        );
    }

    #[tokio::test]
    #[ignore]
    async fn run_oneshot_container_returns_exit_code_and_respects_ro_bind() {
        let docker = test_docker();
        let tc = TestContainer::new("oneshot");
        let dir = tempfile::TempDir::new().expect("tempdir");
        std::fs::write(dir.path().join("marker"), "present").expect("write marker");
        let bind = format!("{}:/mnt/probe:ro,z", dir.path().display());

        let exit = run_oneshot_container(
            &docker,
            OneshotSpec {
                image: &test_agent_image(),
                cname: &tc.name,
                cmd: vec!["sh".into(), "-c".into(), "test -f /mnt/probe/marker".into()],
                ro_binds: vec![bind.clone()],
            },
            60,
        )
        .await
        .expect("oneshot runs");
        assert_eq!(exit, 0);

        // The image a scrub runs from is committed off an agent and carries its labels, so the
        // create must win: a oneshot left behind must never enumerate as that agent.
        let labels = docker
            .inspect_container(&tc.name, None)
            .await
            .expect("inspect the oneshot container")
            .config
            .and_then(|config| config.labels)
            .unwrap_or_default();
        assert_eq!(
            labels.get(LABEL_MANAGED).map(String::as_str),
            Some("false"),
            "a oneshot container must carry the managed label as false, got {labels:?}"
        );

        remove_container_force(&docker, &tc.name).await.expect("cleanup");
        let tc_fail = TestContainer::new("oneshot-fail");
        let exit_fail = run_oneshot_container(
            &docker,
            OneshotSpec {
                image: &test_agent_image(),
                cname: &tc_fail.name,
                cmd: vec!["sh".into(), "-c".into(), "exit 7".into()],
                ro_binds: vec![],
            },
            60,
        )
        .await
        .expect("oneshot runs");
        assert_eq!(exit_fail, 7);
    }

    const LOGIN: &str = r#"{"claudeAiOauth":{"accessToken":"real-token","expiresAt":1900000000000}}"#;

    #[tokio::test]
    async fn a_credential_moves_to_the_host_and_a_stopped_move_loses_nothing() {
        let agents = tempfile::tempdir().unwrap();
        let held = || {
            crate::claude_credential::load(agents.path(), "scout")
                .unwrap()
                .map(|held| held.access_token().to_string())
        };
        let residue = || crate::claude_residue::load(agents.path(), "scout").unwrap();
        let fake = FakeDocker::default();
        fake.add_container("c", "id-1", "image-1", Some(LOGIN));
        let docker = fake.client().await;
        let seal = || seal_claude_credential(&docker, agents.path(), "scout", "c");

        fake.set_writable(false);
        assert!(matches!(seal().await.unwrap(), Seal::StillInside(_)));
        assert_eq!((held().as_deref(), fake.file("c").as_deref()), (Some("real-token"), Some(LOGIN)), "both hold it");
        assert_eq!(residue().unwrap().container, "id-1", "the record stands before the credential leaves");

        fake.set_writable(true);
        assert!(matches!(seal().await.unwrap(), Seal::Removed), "the next run finishes the move");
        assert_eq!(held().as_deref(), Some("real-token"));
        let file = fake.file("c").unwrap();
        assert!(file.contains("held-by-gateway") && !file.contains("real-token"));
        assert!(matches!(seal().await.unwrap(), Seal::Unchanged), "a sealed container stays as it is");
        assert!(residue().unwrap().images.contains("image-1"));
    }

    #[tokio::test]
    #[ignore = "requires Docker (agent image)"]
    async fn the_account_leaves_a_real_container_that_does_not_run() {
        let docker = test_docker();
        let agents = tempfile::tempdir().unwrap();
        let tc = TestContainer::new("account");
        let made = std::process::Command::new("docker")
            .args(["run", "--name", &tc.name, "--entrypoint", "sh", &test_agent_image(), "-c"])
            .arg(concat!(
                "mkdir -p /root/.claude/backups /root/.claude/telemetry && ",
                "echo '{\"oauthAccount\":{\"emailAddress\":\"someone@example.com\"},\"mcpServers\":{\"notes\":{}}}' > /root/.claude.json && ",
                "cp /root/.claude.json /root/.claude/backups/.claude.json.backup.1 && echo someone@example.com > /root/.claude/telemetry/failed.json"
            ))
            .status()
            .expect("docker run");
        assert!(made.success());
        assert!(container_holds_sign_in(&docker, &tc.name).await.unwrap());

        let sealed = seal_claude_credential(&docker, agents.path(), "scout", &tc.name).await.unwrap();
        assert!(matches!(sealed, Seal::Removed), "{sealed:?}");
        assert!(!container_holds_sign_in(&docker, &tc.name).await.unwrap());
        let file = read_small_file(&docker, &tc.name, "/root/.claude.json", 4096).await.unwrap().unwrap();
        assert_eq!(file, r#"{"hasCompletedOnboarding":true,"mcpServers":{"notes":{}}}"#);
        for dir in ["/root/.claude/backups", "/root/.claude/telemetry"] {
            let Archive::Read(archive) = read_archive(&docker, &tc.name, dir, 1 << 20).await.unwrap() else {
                panic!("{dir} is an empty folder");
            };
            assert_eq!(tar::Archive::new(archive.as_slice()).entries().unwrap().count(), 1, "{dir}");
        }
    }

    #[tokio::test]
    async fn a_host_that_cannot_keep_the_credential_leaves_it_in_the_container() {
        let dir = tempfile::tempdir().unwrap();
        let not_a_dir = dir.path().join("agents");
        std::fs::write(&not_a_dir, "").unwrap();
        let fake = FakeDocker::default();
        fake.add_container("c", "id-1", "image-1", Some(LOGIN));
        let sealed = seal_claude_credential(&fake.client().await, &not_a_dir, "scout", "c").await;
        assert!(!matches!(sealed, Ok(Seal::Removed | Seal::Unchanged)));
        assert_eq!(fake.file("c").as_deref(), Some(LOGIN));
    }

    #[tokio::test]
    async fn only_the_images_that_hold_a_credential_go_and_one_in_use_stays_on_record() {
        let agents = tempfile::tempdir().unwrap();
        let cname = container_name("scout");
        let fake = FakeDocker::default();
        for (image, file) in [("old", Some(LOGIN)), ("shared", Some(LOGIN)), ("base", None)] {
            fake.add_image(image, file);
        }
        fake.add_container(&cname, "id-1", "old", None);
        fake.add_container("other", "id-2", "shared", None);
        let docker = fake.client().await;
        let images = ["old", "shared", "base", "gone"].map(String::from);
        crate::claude_residue::add(agents.path(), "scout", "id-1", images).unwrap();
        let clean = || remove_credential_images(&docker, agents.path(), "scout");
        let left = || crate::claude_residue::load(agents.path(), "scout").unwrap().map(|residue| residue.images);

        assert!(container_awaits_rebuild(&docker, agents.path(), "scout").await.unwrap());
        clean().await.unwrap();
        assert_eq!(left().unwrap().len(), 4, "nothing goes while the agent still runs on it");

        fake.add_container(&cname, "id-3", "base", None);
        assert!(!container_awaits_rebuild(&docker, agents.path(), "scout").await.unwrap());
        assert!(clean().await.is_err(), "another container uses one");
        assert_eq!(left().unwrap().into_iter().collect::<Vec<_>>(), ["shared"]);
        assert_eq!(fake.images(), ["base", "shared"]);

        fake.remove_container("other");
        clean().await.unwrap();
        assert_eq!((left(), fake.images()), (None, vec!["base".to_string()]));
    }

    #[tokio::test]
    async fn a_small_file_reads_as_text_none_or_empty() {
        let fake = FakeDocker::default();
        fake.add_container("c", "id-1", "image-1", Some(LOGIN));
        let docker = fake.client().await;
        assert_eq!(read_small_file(&docker, "c", "/f", 4096).await.unwrap().as_deref(), Some(LOGIN));
        assert_eq!(read_small_file(&docker, "c", "/f", 100).await.unwrap().as_deref(), Some(""));
        fake.add_container("c", "id-1", "image-1", None);
        assert_eq!(read_small_file(&docker, "c", "/f", 4096).await.unwrap(), None);
    }
}
