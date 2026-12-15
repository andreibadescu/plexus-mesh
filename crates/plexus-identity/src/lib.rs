//! Workload identity for plexus-mesh: SPIFFE IDs, the certificate authority and
//! the rustls pieces that make proxies verify each other by SPIFFE ID.

mod ca;
pub mod jwt;
mod spiffe;
mod tls;

pub use ca::{Ca, IssuedKey};
pub use spiffe::{SpiffeId, uri_sans};
pub use tls::{
    CertStore, MESH_ALPN, MESH_H2_ALPN, WorkloadCert, client_config, generate_csr,
    http_client_config, inbound_server_config, install_default_provider, key_exchange_group,
    parse_certs, peer_identity, provider, server_config,
};
