//! Guest mode: the operator of a host runs this gateway for someone else, so neither its agents nor
//! its clients may reach into the host. `Settings.guest_mode` holds it, and only the host CLI
//! (`vestad guest-mode`) writes it while no vestad runs, so one run never sees two values.

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::state::{err_response, SharedState};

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

/// Route layer for a surface that belongs to the operator alone. A 403, never a 401: a client
/// answers a 401 by refreshing its session, and the credential here is valid.
pub async fn operator_only(
    State(state): State<SharedState>,
    request: Request,
    next: Next,
) -> Response {
    if state.settings.read().await.guest_mode {
        return err_response(
            StatusCode::FORBIDDEN,
            "the operator of this gateway manages this",
        )
        .into_response();
    }
    next.run(request).await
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
}
