//! Guest mode across a gateway restart: an agent that already holds a host folder comes back
//! without it, reads neutral host facts, and the operator's routes refuse.

use std::time::{Duration, Instant};

use vesta_tests::client::{Client, ProxyAuth};
use vesta_tests::{docker_cmd, exec_in_container, unique_agent, unique_user, TestServerBuilder};

/// Budget for the boot reconcile to recreate the container: a snapshot of a whole agent image.
const RECREATE_TIMEOUT: Duration = Duration::from_mins(5);
const POLL_INTERVAL: Duration = Duration::from_millis(500);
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
    let old_id = running_container_id(&container).expect("agent runs");
    server.shutdown();

    let settings_path = home.path().join(".config/vesta/vestad/settings.json");
    let mut settings: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&settings_path).expect("read settings"))
            .expect("parse settings");
    settings["guest_mode"] = true.into();
    std::fs::write(&settings_path, settings.to_string()).expect("write settings");

    let server = start();
    let client = server.client();
    wait_for_recreated(&container, &old_id);

    let binds = docker_cmd(&["inspect", "-f", "{{json .HostConfig.Binds}}", &container]).expect("binds");
    assert!(!binds.contains(&folder_path), "no bind survives: {binds}");
    let hostname = exec_in_container(&container, ". /run/vestad-env && echo $VESTAD_HOSTNAME").expect("hostname");
    assert_eq!(hostname, "vesta");
    let search = exec_in_container(&container, "grep -c '^search' /etc/resolv.conf || true").expect("resolv.conf");
    assert_eq!(search, "0", "no search domain reaches the agent");

    assert_eq!(grant_folder(&client, &agent, &folder_path), 403);
    let (status, body) = status_and_body(&client, &format!("/agents/{agent}/mounts"), ProxyAuth::ApiKey);
    assert_eq!((status, body.contains(&folder_path)), (200, false));
    for path in ["/host/folders", "/gateway/logs"] {
        let (status, body) = status_and_body(&client, path, ProxyAuth::ApiKey);
        assert_eq!(status, 403, "{path}");
        assert!(body.contains("\"error\""), "{path} explains itself: {body}");
    }
    let token = exec_in_container(&container, ". /run/vestad-env && printf %s \"$AGENT_TOKEN\"")
        .expect("agent token");
    assert_eq!(status_and_body(&client, "/gateway/logs", ProxyAuth::AgentToken(&token)).0, 403);
    assert_eq!(status_and_body(&client, "/gateway/logs", ProxyAuth::None).0, 401);

    client.destroy_agent(&agent).expect("destroy agent");
}
