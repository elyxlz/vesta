//! A Docker daemon in memory, for tests: containers that have a credentials file and
//! the CLI's own file, and images that have the first. A route it
//! does not know answers 404, so a test never reaches the real daemon.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use bollard::Docker;
use serde_json::{json, Value};

use crate::guest_access_tests::listen;

struct Container {
    id: String,
    image: String,
    running: bool,
    created: Option<String>,
    file: Option<String>,
    /// The CLI's own file, which can name an account.
    account: Option<String>,
    /// The agent's own config store.
    config: Option<String>,
}

#[derive(Default)]
struct Machine {
    containers: BTreeMap<String, Container>,
    images: BTreeMap<String, Option<String>>,
    read_only: bool,
    refuses_starts: bool,
    refuses_creates: bool,
}

#[derive(Clone, Default)]
pub(crate) struct FakeDocker(Arc<Mutex<Machine>>);

fn refused(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({"message": message}))).into_response()
}

fn archive(file: &str) -> Response {
    let mut builder = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_size(file.len() as u64);
    header.set_cksum();
    builder.append_data(&mut header, "f", file.as_bytes()).expect("append");
    builder.into_inner().expect("a tar").into_response()
}

fn first_file(tar: &[u8]) -> (String, String) {
    let mut opened = tar::Archive::new(tar);
    let mut entry = opened.entries().expect("entries").next().expect("one file").expect("an entry");
    let name = entry.path().expect("a path").display().to_string();
    (name, std::io::read_to_string(&mut entry).expect("text"))
}

impl FakeDocker {
    fn machine(&self) -> MutexGuard<'_, Machine> {
        self.0.lock().expect("machine")
    }

    /// A container that does not run, in the place of one with the same name.
    pub(crate) fn add_container(&self, name: &str, id: &str, image: &str, file: Option<&str>) {
        let container =
            Container { id: id.into(), image: image.into(), running: false, created: None, file: file.map(str::to_string), account: None, config: None };
        self.machine().containers.insert(name.into(), container);
    }

    pub(crate) fn remove_container(&self, name: &str) {
        self.machine().containers.remove(name);
    }

    pub(crate) fn add_image(&self, image: &str, file: Option<&str>) {
        self.machine().images.insert(image.into(), file.map(str::to_string));
    }

    pub(crate) fn images(&self) -> Vec<String> {
        self.machine().images.keys().cloned().collect()
    }

    pub(crate) fn set_running(&self, name: &str, running: bool) {
        self.machine().containers.get_mut(name).expect("a container").running = running;
    }

    pub(crate) fn set_created_now(&self, name: &str) {
        let now = time::OffsetDateTime::now_utc().format(&time::format_description::well_known::Rfc3339).expect("a time");
        self.machine().containers.get_mut(name).expect("a container").created = Some(now);
    }

    pub(crate) fn is_running(&self, name: &str) -> bool {
        self.machine().containers[name].running
    }

    pub(crate) fn set_writable(&self, writable: bool) {
        self.machine().read_only = !writable;
    }

    pub(crate) fn refuse_starts(&self, refuse: bool) {
        self.machine().refuses_starts = refuse;
    }

    pub(crate) fn refuse_creates(&self, refuse: bool) {
        self.machine().refuses_creates = refuse;
    }

    pub(crate) fn file(&self, container: &str) -> Option<String> {
        self.machine().containers[container].file.clone()
    }

    pub(crate) fn set_account(&self, container: &str, text: &str) {
        self.machine().containers.get_mut(container).expect("a container").account = Some(text.into());
    }

    pub(crate) fn set_config(&self, container: &str, text: &str) {
        self.machine().containers.get_mut(container).expect("a container").config = Some(text.into());
    }

    pub(crate) fn account(&self, container: &str) -> Option<String> {
        self.machine().containers[container].account.clone()
    }

    pub(crate) async fn client(&self) -> Docker {
        let port = listen(Router::new().fallback(Self::answer).with_state(self.clone())).await;
        Docker::connect_with_http(&format!("http://127.0.0.1:{port}"), 5, bollard::API_DEFAULT_VERSION).expect("client")
    }

    async fn answer(State(fake): State<Self>, request: Request) -> Response {
        let (parts, body) = request.into_parts();
        let body = axum::body::to_bytes(body, 1 << 20).await.expect("body");
        let is_version = |part: &str| part.starts_with("v1.");
        let path: Vec<&str> = parts.uri.path().split('/').filter(|part| !part.is_empty() && !is_version(part)).collect();
        let mut machine = fake.machine();
        match (&parts.method, path.as_slice()) {
            (&Method::POST, ["networks", "create"]) => {
                (StatusCode::CREATED, Json(json!({"Id": "net", "Warning": ""}))).into_response()
            }
            (&Method::GET, ["images", "json"]) => {
                let image = |tag: &String| json!({
                    "Id": tag, "ParentId": "", "RepoTags": [tag], "RepoDigests": [], "Created": 0,
                    "Size": 0, "SharedSize": 0, "Labels": {}, "Containers": 0,
                });
                Json(machine.images.keys().map(image).collect::<Vec<_>>()).into_response()
            }
            (&Method::POST, ["containers", "create"]) if machine.refuses_creates => {
                refused(StatusCode::INTERNAL_SERVER_ERROR, "no")
            }
            (&Method::POST, ["containers", "create"]) => {
                let query = parts.uri.query().unwrap_or_default();
                let name = query.split('&').find_map(|pair| pair.strip_prefix("name=")).expect("a name");
                let wanted: Value = serde_json::from_slice(&body).expect("json");
                let image = wanted["Image"].as_str().expect("an image").to_string();
                let Some(file) = machine.images.get(&image).cloned() else {
                    return refused(StatusCode::NOT_FOUND, "no such image");
                };
                machine.containers.insert(name.into(), Container { id: name.into(), image, running: false, created: None, file, account: None, config: None });
                (StatusCode::CREATED, Json(json!({"Id": name, "Warnings": []}))).into_response()
            }
            (&Method::DELETE, ["images", image]) => {
                if machine.containers.values().any(|container| container.image == *image) {
                    return refused(StatusCode::CONFLICT, "a container uses it");
                }
                match machine.images.remove(*image) {
                    Some(_) => Json(json!([{"Deleted": image}])).into_response(),
                    None => refused(StatusCode::NOT_FOUND, "no such image"),
                }
            }
            (method, ["containers", name, rest @ ..]) => {
                let read_only = machine.read_only;
                let refuses_starts = machine.refuses_starts;
                if *method == Method::DELETE {
                    return match machine.containers.remove(*name) {
                        Some(_) => StatusCode::NO_CONTENT.into_response(),
                        None => refused(StatusCode::NOT_FOUND, "no such container"),
                    };
                }
                let Some(container) = machine.containers.get_mut(*name) else {
                    return refused(StatusCode::NOT_FOUND, "no such container");
                };
                match rest {
                    ["json"] => Json(json!({
                        "Id": container.id,
                        "Image": container.image,
                        "Created": container.created,
                        "State": {"Status": if container.running { "running" } else { "exited" }, "Running": container.running},
                    }))
                    .into_response(),
                    ["start"] if refuses_starts => refused(StatusCode::INTERNAL_SERVER_ERROR, "no"),
                    ["start" | "stop"] => {
                        container.running = rest == ["start"];
                        StatusCode::NO_CONTENT.into_response()
                    }
                    ["archive"] if *method == Method::GET => {
                        let query = parts.uri.query().unwrap_or_default();
                        let file = if query.contains(".claude.json") || query.contains("backups") {
                            // The old copy and the folder of copies are not in this machine.
                            container.account.as_ref().filter(|_| query.ends_with(".claude.json"))
                        } else if query.contains("config.json") {
                            container.config.as_ref()
                        } else {
                            container.file.as_ref()
                        };
                        file.map_or_else(|| refused(StatusCode::NOT_FOUND, "no such file"), |file| archive(file))
                    }
                    ["archive"] => {
                        let (name, text) = first_file(&body);
                        let place = match name.as_str() {
                            ".credentials.json" => &mut container.file,
                            ".claude.json" => &mut container.account,
                            // The notes that vestad leaves in the agent's data folder.
                            _ => return StatusCode::OK.into_response(),
                        };
                        if read_only {
                            return refused(StatusCode::INTERNAL_SERVER_ERROR, "read-only");
                        }
                        *place = Some(text);
                        StatusCode::OK.into_response()
                    }
                    _ => refused(StatusCode::NOT_FOUND, "no such route"),
                }
            }
            _ => refused(StatusCode::NOT_FOUND, "no such route"),
        }
    }
}
