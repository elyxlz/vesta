// cargo builds the vestad binary for this integration-test crate and exposes its path via
// the compile-time CARGO_BIN_EXE_vestad. Hand it to the shared harness (which prefers
// VESTAD_BIN) before the LazyLock TestServer initializes, so we never run a stale binary.
#[ctor::ctor(unsafe)]
fn _point_harness_at_built_vestad() {
    std::env::set_var("VESTAD_BIN", env!("CARGO_BIN_EXE_vestad"));
}

mod agent_code;
mod auth;
mod backup;
mod egress;
mod gateway_update;
mod guest_mode;
mod health;
mod layout;
mod lifecycle;
mod ports;
mod provision;
mod rename;
mod service_keys;
mod sync;
mod upstream;
mod websocket;
