//! Guest mode on a real gateway. Across a restart, an agent that already holds a host folder comes
//! back without it, reaches no host port but its gateway's, reads neutral host facts, and a guest
//! reaches only their own surface. Turning the mode off brings the agent back to its own network.
//! The `vestad guest-mode` tests run the binary alone, with no gateway and no Docker.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use vesta_tests::client::{Client, ProxyAuth};
use vesta_tests::{docker_cmd, exec_in_container, find_vestad, unique_agent, unique_user, TestServerBuilder};

/// Budget for the boot reconcile to recreate the container: a snapshot of a whole agent image.
const RECREATE_TIMEOUT: Duration = Duration::from_mins(5);
const POLL_INTERVAL: Duration = Duration::from_millis(500);
const RECOVERY_TIMEOUT: Duration = Duration::from_mins(1);
/// Three passes of vestad's status poll, enough for it to act on what it sees.
const STATUS_POLLS: Duration = Duration::from_secs(9);
const GRANT_PATH: &str = "/mnt/granted";

fn running_container_id(container: &str) -> Option<String> {
    docker_cmd(&["ps", "-q", "--no-trunc", "--filter", &format!("name=^{container}$")])
        .ok()
        .filter(|id| !id.is_empty())
}

fn wait_for_recreated(container: &str, old_id: &str) {
    let deadline = Instant::now() + RECREATE_TIMEOUT;
    while running_container_id(container).is_none_or(|id| id == old_id) {
        assert!(
            Instant::now() < deadline,
            "{container} was not recreated and started within {RECREATE_TIMEOUT:?}"
        );
        std::thread::sleep(POLL_INTERVAL);
    }
}

fn grant_folder(client: &Client, agent: &str, host_path: &str) -> u16 {
    let body = serde_json::json!({"mounts": [{"host_path": host_path, "container_path": GRANT_PATH}]});
    client
        .proxy_put_json(&format!("/agents/{agent}/mounts"), ProxyAuth::ApiKey, &body)
        .expect("put mounts")
        .0
}

fn status_and_body(client: &Client, path: &str, auth: ProxyAuth) -> (u16, String) {
    client.proxy_get(path, auth).expect("get")
}

fn network_mode(container: &str) -> String {
    docker_cmd(&["inspect", "-f", "{{.HostConfig.NetworkMode}}", container]).expect("network mode")
}

fn reaches_host_port(container: &str, port: u16) -> bool {
    let connect = format!("timeout 5 bash -c '</dev/tcp/host.docker.internal/{port}'");
    exec_in_container(container, &connect).is_ok()
}

#[test]
fn turning_guest_mode_on_isolates_an_existing_agent_from_the_host() {
    let home = tempfile::tempdir().expect("home");
    let folder = tempfile::tempdir().expect("host folder");
    let folder_path = folder.path().to_str().expect("utf-8 path").to_string();
    let user = unique_user("guest");
    let start = || {
        TestServerBuilder::new()
            .user(&user)
            .home(home.path().to_path_buf())
            .start()
            .expect("start vestad")
    };

    let mut server = start();
    let agent = server.client().create_agent(&unique_agent("guest")).expect("create agent");
    let container = format!("vesta-{user}-{agent}");
    assert_eq!(grant_folder(&server.client(), &agent, &folder_path), 200);
    server.client().restart_agent(&agent).expect("apply the grant");
    exec_in_container(&container, &format!("test -d {GRANT_PATH}")).expect("the grant is mounted");
    let host_service = std::net::TcpListener::bind("0.0.0.0:0").expect("bind a host service");
    let host_port = host_service.local_addr().expect("addr").port();
    assert!(reaches_host_port(&container, host_port), "an ordinary agent reaches the host");
    let old_id = running_container_id(&container).expect("agent runs");
    server.shutdown();

    let config_dir = home.path().join(".config/vesta/vestad");
    let cli = GuestModeCli::new(home.path());
    let turned_on = cli.run_as(&user, "on");
    let said = String::from_utf8_lossy(&turned_on.stderr);
    assert!(turned_on.status.success(), "guest mode turns on: {said}");
    assert!(said.contains(&format!("agents to rebuild, one after the other: {agent} (")), "{said}");
    assert!(said.contains("free disk space needed: "), "{said}");

    let mut server = start();
    let client = server.client();
    wait_for_recreated(&container, &old_id);

    let binds = docker_cmd(&["inspect", "-f", "{{json .HostConfig.Binds}}", &container]).expect("binds");
    assert!(!binds.contains(&folder_path), "no bind survives: {binds}");
    let hostname = exec_in_container(&container, ". /run/vestad-env && echo $VESTAD_HOSTNAME").expect("hostname");
    assert_eq!(hostname, "vesta");
    let search = exec_in_container(&container, "grep -c '^search' /etc/resolv.conf || true").expect("resolv.conf");
    assert_eq!(search, "0", "no search domain reaches the agent");

    assert!(network_mode(&container).starts_with("container:"), "the filter's sidecar holds the network");
    assert!(!reaches_host_port(&container, host_port), "no other host port answers");
    exec_in_container(&container, ". /run/vestad-env && curl -skf -m 10 -o /dev/null https://$BOX_HOST:$VESTAD_PORT/health")
        .expect("the agent still reaches its own gateway");

    assert_eq!(grant_folder(&client, &agent, &folder_path), 403);
    let (status, body) = status_and_body(&client, &format!("/agents/{agent}/mounts"), ProxyAuth::ApiKey);
    assert_eq!((status, body.contains(&folder_path)), (200, false));
    let (status, body) = status_and_body(&client, "/host/folders", ProxyAuth::ApiKey);
    assert_eq!((status, body.contains("\"error\"")), (403, true), "the refusal explains itself: {body}");
    assert_eq!(status_and_body(&client, "/gateway/logs", ProxyAuth::ApiKey).0, 200, "the operator reads the logs");
    let token = exec_in_container(&container, ". /run/vestad-env && printf %s \"$AGENT_TOKEN\"")
        .expect("agent token");
    assert_eq!(status_and_body(&client, "/gateway/logs", ProxyAuth::AgentToken(&token)).0, 403);
    assert_eq!(status_and_body(&client, "/gateway/logs", ProxyAuth::None).0, 401);

    let env_line = exec_in_container(&container, "grep -c '^export VESTA_GUEST_MODE=1$' /run/vestad-env")
        .expect("the agent reads the mode");
    assert_eq!(env_line, "1");
    let guest_key = std::fs::read_to_string(config_dir.join("guest-key")).expect("guest key");
    let guest = ProxyAuth::Bearer(&guest_key);
    for (path, expected) in [
        (format!("/agents/{agent}"), 200),
        ("/gateway/info".to_string(), 200),
        (format!("/agents/{agent}/usage"), 403),
        (format!("/agents/{agent}/%70rovider"), 403),
        (format!("/agents/{agent}/logs"), 403),
        ("/agents".to_string(), 403),
        ("/gateway/logs".to_string(), 403),
    ] {
        assert_eq!(status_and_body(&client, &path, guest).0, expected, "{path}");
    }

    let sidecar = network_mode(&container).trim_start_matches("container:").to_string();
    let is_running = |id: &str| docker_cmd(&["inspect", "-f", "{{.State.Running}}", id]).expect("state") == "true";
    // What a restart of the Docker daemon alone leaves behind: both down, and vestad still up.
    docker_cmd(&["kill", &sidecar, &container]).expect("kill both");
    let deadline = Instant::now() + RECOVERY_TIMEOUT;
    while running_container_id(&container).is_none() {
        assert!(Instant::now() < deadline, "vestad starts the agent again");
        std::thread::sleep(POLL_INTERVAL);
    }
    assert!(is_running(&sidecar));
    assert!(!reaches_host_port(&container, host_port), "the filter is back before the agent");

    client.stop_agent(&agent).expect("stop agent");
    docker_cmd(&["kill", &sidecar]).expect("kill the sidecar");
    std::thread::sleep(STATUS_POLLS);
    assert_eq!((is_running(&container), is_running(&sidecar)), (false, false), "a stopped agent stays stopped");
    client.start_agent(&agent).expect("start agent");

    let guest_id = running_container_id(&container).expect("agent runs");
    server.shutdown();
    let turned_off = cli.run_as(&user, "off");
    let said = String::from_utf8_lossy(&turned_off.stderr);
    assert!(turned_off.status.success() && said.contains(&agent), "guest mode turns off: {said}");
    let server = start();
    wait_for_recreated(&container, &guest_id);
    assert_eq!(network_mode(&container), format!("vesta-agent-{user}-{agent}"));
    assert!(reaches_host_port(&container, host_port), "the agent is back on its own network");

    server.client().destroy_agent(&agent).expect("destroy agent");
}

fn claude_credentials(token: &str) -> String {
    let expires_at = 4_000_000_000_000_i64;
    serde_json::json!({"claudeAiOauth": {"accessToken": token, "expiresAt": expires_at, "scopes": ["user:inference"]}})
        .to_string()
}

/// No file, process environment, or log of the container holds `token`, and neither does its image.
fn assert_out_of_the_container(container: &str, token: &str) {
    let search = format!("grep -rlF {token} /root /etc /proc/[0-9]*/environ 2>/dev/null || true");
    assert_eq!(exec_in_container(container, &search).expect("search the container"), "");
    let image = docker_cmd(&["inspect", "-f", "{{.Config.Image}}", container]).expect("image");
    let files = format!("grep -rlF {token} /root /etc 2>/dev/null || true");
    let found = docker_cmd(&["run", "--rm", "--entrypoint", "sh", &image, "-c", &files]).expect("search the image");
    assert_eq!(found, "");
    assert!(!docker_cmd(&["logs", container]).expect("logs").contains(token));
}

#[test]
fn guest_mode_keeps_the_claude_credential_out_of_the_container() {
    let home = tempfile::tempdir().expect("home");
    let user = unique_user("guest");
    let start = || {
        TestServerBuilder::new().user(&user).home(home.path().to_path_buf()).start().expect("start vestad")
    };
    let agents_dir = home.path().join(".config/vesta/vestad/agents");
    let held = |agent: &str| std::fs::read_to_string(agents_dir.join(format!("{agent}.claude.json"))).ok();
    let in_container = |container: &str| {
        exec_in_container(container, "cat /root/.claude/.credentials.json").expect("the credentials file")
    };

    let mut server = start();
    let client = server.client();
    let agent = client.create_agent(&unique_agent("held")).expect("create agent");
    let container = format!("vesta-{user}-{agent}");
    client.sign_in_claude(&agent, &claude_credentials("first-fake-token"), "opus").expect("sign in");
    assert!(in_container(&container).contains("first-fake-token"));
    assert_eq!(held(&agent), None);
    let name_account = concat!(
        "echo '{\"oauthAccount\":{\"emailAddress\":\"fake-claude-account@example.com\"},\"mcpServers\":{\"notes\":{\"command\":\"true\"}}}' > /root/.claude.json",
        " && mkdir -p /root/.claude/backups && cp /root/.claude.json /root/.claude/backups/.claude.json.backup.1",
    );
    exec_in_container(&container, name_account).expect("what the CLI writes at a sign-in");
    let backup = client.create_backup(&agent).expect("back up");
    let old_id = running_container_id(&container).expect("agent runs");
    server.shutdown();

    // The move of an agent that is already signed in.
    let turned_on = GuestModeCli::new(home.path()).run_as(&user, "on");
    assert!(turned_on.status.success(), "guest mode turns on: {}", String::from_utf8_lossy(&turned_on.stderr));
    let server = start();
    let client = server.client();
    wait_for_recreated(&container, &old_id);
    assert!(held(&agent).expect("the host holds it").contains("first-fake-token"));
    let mode = std::fs::metadata(agents_dir.join(format!("{agent}.claude.json"))).expect("metadata").permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    assert!(in_container(&container).contains("held-by-gateway"));
    assert_out_of_the_container(&container, "first-fake-token");
    assert_out_of_the_container(&container, "fake-claude-account@example.com");
    exec_in_container(&container, "grep -q '\"notes\"' /root/.claude.json").expect("the agent's own setting stays");

    // The relay answers through the one port that the agent's filter leaves open.
    let relay = ". /run/vestad-env && curl -sk -m 10 -H \"X-Agent-Token: $AGENT_TOKEN\" https://$BOX_HOST:$VESTAD_PORT/agents/$AGENT_NAME/anthropic/v1/files";
    let answer = exec_in_container(&container, relay).expect("the relay answers the agent");
    assert!(answer.contains("the gateway does not relay this request"), "{answer}");

    // The report is truthful during the clean-up, and the clean-up ends by itself.
    let on_host = format!("\n{agent}: the claude token is on the host\n");
    let deadline = Instant::now() + RECREATE_TIMEOUT;
    let cli = GuestModeCli::new(home.path());
    while !cli.stdout_as(&user, "show").contains(&on_host) {
        assert!(Instant::now() < deadline, "the token is not only on the host after {RECREATE_TIMEOUT:?}");
        std::thread::sleep(POLL_INTERVAL);
    }

    // A new sign-in, then a backup from before the mode: the host's credential wins.
    client.sign_in_claude(&agent, &claude_credentials("second-fake-token"), "opus").expect("sign in");
    client.restore_backup(&agent, &backup.id).expect("restore");
    client.wait_until_running(&agent, 60).expect("the restored agent runs");
    assert!(held(&agent).expect("the host holds it").contains("second-fake-token"));
    assert!(in_container(&container).contains("held-by-gateway"));
    assert_out_of_the_container(&container, "first-fake-token");
    assert_out_of_the_container(&container, "second-fake-token");
    assert_out_of_the_container(&container, "fake-claude-account@example.com");

    let renamed = client.rename_agent(&agent, &unique_agent("moved")).expect("rename");
    assert_eq!(held(&agent), None);
    assert!(held(&renamed).expect("it follows the agent").contains("second-fake-token"));
    client.destroy_agent(&renamed).expect("destroy agent");
    assert_eq!(held(&renamed), None);
}

/// `vestad guest-mode` against a home of its own. A `systemctl` stub on PATH says that no service
/// runs and records what it is asked, so no test reaches the unit of the user who runs it.
struct GuestModeCli {
    home: PathBuf,
    bin: tempfile::TempDir,
}

const TRACE_FILES: [&str; 5] = [
    "devices.json",
    "mobile-devices.json",
    "user-notifications.jsonl",
    "user-notifications-seen",
    "service-keys.json",
];
const LAN_STATUS: &str = r#"{"version":"0","user":"u","port":7860,"dev_mode":false,"expose_lan":true,"lan_url":"https://192.168.1.9:7860","tunnel":"Disabled","pid":1}"#;
const TUNNEL_CONFIG: &str = r#"{"tunnel_id":"t","tunnel_token":"t","hostname":"calm-otter.example.com"}"#;

fn succeeded(action: &str, output: Output) -> String {
    assert!(output.status.success(), "{action}: {}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout).expect("utf-8")
}

impl GuestModeCli {
    fn new(home: &Path) -> Self {
        let bin = tempfile::tempdir().expect("bin");
        let stub = bin.path().join("systemctl");
        let log = bin.path().join("calls");
        std::fs::write(&stub, format!("#!/bin/sh\necho \"$@\" >> {}\nexit 3\n", log.display())).expect("write stub");
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).expect("make the stub run");
        Self { home: home.to_path_buf(), bin }
    }

    fn command(&self, action: &str) -> Command {
        let mut command = Command::new(find_vestad().expect("vestad binary"));
        let path = std::env::var("PATH").unwrap_or_default();
        command
            .args(["guest-mode", action])
            .current_dir(&self.home)
            .env("HOME", &self.home)
            .env("PATH", format!("{}:{path}", self.bin.path().display()))
            .env_remove("XDG_RUNTIME_DIR")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .env_remove("VESTA_CLOUD_MANAGED")
            .env_remove("VESTA_MANAGED");
        command
    }

    fn run(&self, action: &str) -> Output {
        self.command(action).output().expect("run vestad")
    }

    /// Stdout of a run that must succeed.
    fn stdout(&self, action: &str) -> String {
        succeeded(action, self.run(action))
    }

    /// A run for a gateway that runs its agents as `user`.
    fn run_as(&self, user: &str, action: &str) -> Output {
        self.command(action).env("USER", user).output().expect("run vestad")
    }

    fn stdout_as(&self, user: &str, action: &str) -> String {
        succeeded(action, self.run_as(user, action))
    }

    fn config_dir(&self) -> PathBuf {
        self.home.join(".config/vesta/vestad")
    }

    fn file(&self, name: &str) -> Option<String> {
        std::fs::read_to_string(self.config_dir().join(name)).ok()
    }

    fn write(&self, name: &str, content: &str) {
        std::fs::create_dir_all(self.config_dir()).expect("config dir");
        std::fs::write(self.config_dir().join(name), content).expect("write");
    }

    fn stored_mode(&self) -> bool {
        let settings = self.file("settings.json").expect("settings");
        serde_json::from_str::<serde_json::Value>(&settings).expect("json")["guest_mode"] == true
    }
}

#[test]
fn guest_mode_on_prints_one_link_and_starts_from_nothing() {
    let home = tempfile::tempdir().expect("home");
    let cli = GuestModeCli::new(home.path());
    for name in TRACE_FILES {
        cli.write(name, "[]");
    }
    cli.write("api-key", "old-key");
    cli.write("tunnel.json", TUNNEL_CONFIG);

    let printed = cli.stdout("on");
    let (guest, operator) = (cli.file("guest-key").expect("guest key"), cli.file("api-key").expect("api key"));
    assert_eq!(printed, format!("https://calm-otter.example.com/app#k={guest}\n"));
    assert_ne!(operator, "old-key");
    assert!(cli.stored_mode());
    for name in TRACE_FILES {
        assert_eq!(cli.file(name), None, "{name}");
    }

    // A second run, and the link alone, change nothing.
    cli.write("service-keys.json", "{}");
    assert_eq!(cli.stdout("on"), printed);
    assert_eq!(cli.stdout("link"), printed);
    assert_eq!(cli.stdout("show"), "guest mode is on\n");
    assert_eq!(cli.file("api-key").as_deref(), Some(operator.as_str()));
    assert!(cli.file("service-keys.json").is_some());
}

#[test]
fn guest_mode_off_ends_the_guest_and_a_new_on_makes_another_link() {
    let home = tempfile::tempdir().expect("home");
    let cli = GuestModeCli::new(home.path());
    cli.write("tunnel.json", TUNNEL_CONFIG);
    let first = cli.stdout("on");
    let operator = cli.file("api-key");
    cli.write("service-keys.json", "{}");

    for _ in 0..2 {
        assert_eq!(cli.stdout("off"), "guest mode is off\n");
        assert_eq!((cli.file("guest-key"), cli.file("service-keys.json")), (None, None));
        assert_eq!(cli.file("api-key"), operator, "the operator's key stays");
        assert!(!cli.stored_mode());
    }
    let link = cli.run("link");
    assert_eq!((link.status.success(), link.stdout.len()), (false, 0));
    assert_ne!(cli.stdout("on"), first);
}

#[test]
fn a_new_link_ends_the_old_one_and_leaves_the_operator_alone() {
    let home = tempfile::tempdir().expect("home");
    let cli = GuestModeCli::new(home.path());
    cli.write("tunnel.json", TUNNEL_CONFIG);
    assert!(!cli.run("new-link").status.success(), "the mode is off");
    assert_eq!(cli.file("guest-key"), None);

    let first = cli.stdout("on");
    let operator = cli.file("api-key");
    cli.write("service-keys.json", "{}");
    cli.write("devices.json", "{}");
    let mut settings: serde_json::Value = serde_json::from_str(&cli.file("settings.json").expect("settings")).expect("json");
    settings["services"] = serde_json::json!({"scout": {"page": {"port": 60_000, "public": true}}});
    cli.write("settings.json", &settings.to_string());
    let renewed = cli.run("new-link");
    assert!(String::from_utf8_lossy(&renewed.stderr).contains("each running agent restarts"));
    let second = succeeded("new-link", renewed);
    let stored: serde_json::Value = serde_json::from_str(&cli.file("settings.json").expect("settings")).expect("json");
    assert_eq!(stored["services"], serde_json::json!({}));
    let guest = cli.file("guest-key").expect("guest key");
    assert_eq!(second, format!("https://calm-otter.example.com/app#k={guest}\n"));
    assert_ne!(second, first);
    assert_eq!(cli.stdout("link"), second);
    assert_eq!(cli.file("api-key"), operator);
    assert_eq!((cli.file("service-keys.json"), cli.file("devices.json")), (None, None));
    assert!(cli.stored_mode());
}

#[test]
fn guest_mode_off_names_the_host_folders_it_takes_away() {
    let home = tempfile::tempdir().expect("home");
    let cli = GuestModeCli::new(home.path());
    let settings = serde_json::json!({
        "guest_mode": true,
        "agents": {"scout": {"mounts": [{"host_path": "/mnt/photos", "container_path": "/mnt/photos"}]}},
        "services": {"scout": {"page": {"port": 60_000, "public": true}}},
    });
    cli.write("settings.json", &settings.to_string());
    let off = cli.run("off");
    assert!(off.status.success());
    assert!(String::from_utf8_lossy(&off.stderr).contains("scout: /mnt/photos"));
    let stored: serde_json::Value =
        serde_json::from_str(&cli.file("settings.json").expect("settings")).expect("json");
    assert_eq!(stored["agents"]["scout"]["mounts"], serde_json::json!([]));
    assert_eq!(stored["services"], serde_json::json!({}));
}

#[test]
fn a_link_on_the_lan_comes_with_a_warning() {
    let home = tempfile::tempdir().expect("home");
    let cli = GuestModeCli::new(home.path());
    cli.write("status.json", LAN_STATUS);
    let on = cli.run("on");
    assert!(String::from_utf8_lossy(&on.stdout).starts_with("https://192.168.1.9:7860/app#k="));
    assert!(String::from_utf8_lossy(&on.stderr).contains("the mobile app refuses it"));

    cli.write("tunnel.json", TUNNEL_CONFIG);
    let link = cli.run("link");
    assert!(link.status.success());
    assert!(!String::from_utf8_lossy(&link.stderr).contains("the mobile app refuses it"));
}

#[test]
fn the_report_names_each_agent_and_never_guesses_without_docker() {
    let home = tempfile::tempdir().expect("home");
    let cli = GuestModeCli::new(home.path());
    std::fs::create_dir_all(cli.config_dir().join("agents")).expect("agents");
    cli.write("agents/scout.env", "");
    let no_docker = format!("unix://{}", home.path().join("no-docker.sock").display());
    cli.write("settings.json", &serde_json::json!({"guest_mode": true, "docker_socket": no_docker}).to_string());
    assert_eq!(cli.stdout("show"), "guest mode is on\nscout: unknown; docker or a file of the agent is unreadable\n");

    // Without Docker nothing can be checked, so the mode does not change either.
    let off = cli.run("off");
    assert!(!off.status.success() && cli.stored_mode());
    assert!(String::from_utf8_lossy(&off.stderr).contains("nothing was changed"));
}

#[test]
fn a_guest_mode_run_that_stopped_halfway_is_finished_by_the_next_one() {
    let home = tempfile::tempdir().expect("home");
    let cli = GuestModeCli::new(home.path());
    cli.write("tunnel.json", TUNNEL_CONFIG);
    cli.write("devices.json", "[]");
    // A directory where the log belongs stops the run between its steps.
    let blocked = cli.config_dir().join("user-notifications.jsonl");
    std::fs::create_dir(&blocked).expect("block");
    let stopped = cli.run("on");
    assert_eq!((stopped.status.success(), stopped.stdout.len()), (false, 0));
    assert_eq!(cli.stdout("show"), "guest mode is off\n");

    std::fs::remove_dir(&blocked).expect("unblock");
    assert!(cli.stdout("on").contains("/app#k="));
    assert!(cli.stored_mode());

    // The mode on with no guest key is a run that never finished.
    std::fs::remove_file(cli.config_dir().join("guest-key")).expect("remove the key");
    assert!(!cli.run("link").status.success());
    assert!(cli.stdout("on").contains("/app#k="));

    // The mode off with a guest key left behind is one too.
    cli.stdout("off");
    cli.write("guest-key", "left-behind");
    cli.stdout("off");
    assert_eq!(cli.file("guest-key"), None);
}

#[test]
fn guest_mode_on_before_the_first_start_prints_no_link() {
    let home = tempfile::tempdir().expect("home");
    let cli = GuestModeCli::new(home.path());
    assert_eq!(cli.stdout("on"), "");
    assert!(cli.stored_mode() && cli.file("guest-key").is_some() && cli.file("api-key").is_some());
    assert!(!cli.run("link").status.success());
}

#[test]
fn guest_mode_on_refuses_a_gateway_paired_with_vesta_cloud() {
    let home = tempfile::tempdir().expect("home");
    let cli = GuestModeCli::new(home.path());
    cli.write("api-key", "paired-key");
    let managed = cli.command("on").env("VESTA_CLOUD_MANAGED", "1").output().expect("run vestad");
    cli.write("vesta-cloud-account.json", r#"{"server_id":"s","control_url":"https://cloud.example.com"}"#);
    let paired = cli.run("on");
    for refused in [managed, paired] {
        assert!(!refused.status.success());
        assert!(String::from_utf8_lossy(&refused.stderr).contains("Vesta Cloud"));
    }
    assert_eq!(cli.file("api-key").as_deref(), Some("paired-key"));
    assert_eq!(cli.file("guest-key"), None);
}
