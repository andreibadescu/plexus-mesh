//! Protobuf contract between `plexus-control` and `plexus-proxy`.

#[allow(clippy::all, unused_qualifications)]
pub mod v1 {
    tonic::include_proto!("plexus.mesh.v1");
}

pub mod delta;

/// Metadata key carrying the workload token on every control plane call.
pub const AUTHORIZATION: &str = "authorization";

/// Whether `name` can name a gateway TLS credential: a directory directly under
/// the proxy's certificate directory, as a Kubernetes Secret name would be.
pub fn valid_credential_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 253
        && !name.starts_with('.')
        && !name.contains("..")
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.')
}

#[cfg(test)]
mod tests {
    #[test]
    fn credential_names_stay_in_their_directory() {
        for ok in ["shop-cert", "a", "ingress.example.com"] {
            assert!(super::valid_credential_name(ok), "{ok}");
        }
        for bad in [
            "", ".", "..", "../etc", "a/b", ".hidden", "a..b", "Upper", "a b",
        ] {
            assert!(!super::valid_credential_name(bad), "{bad}");
        }
    }
}
