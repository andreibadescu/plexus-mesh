//! In-process end-to-end tests: the real control plane (local mode), real
//! proxies and echo servers talking over 127.0.0.1.

// Test helpers panic on setup failures by design.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod access_policy;
mod ambient;
mod common;
mod config_deltas;
mod config_distribution;
mod config_scopes;
mod egress;
mod gateway;
mod http2_between_proxies;
mod http_hops;
mod proxy_traffic;
mod request_policy;
mod workload_identity;
