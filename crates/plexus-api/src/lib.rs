//! Protobuf contract between `plexus-control` and `plexus-proxy`.

#[allow(clippy::all, unused_qualifications)]
pub mod v1 {
    tonic::include_proto!("plexus.mesh.v1");
}

/// Metadata key carrying the workload token on every control plane call.
pub const AUTHORIZATION: &str = "authorization";
