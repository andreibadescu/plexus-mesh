fn main() -> Result<(), Box<dyn std::error::Error>> {
    tonic_prost_build::configure().compile_protos(
        &[
            "proto/plexus/mesh/v1/discovery.proto",
            "proto/plexus/mesh/v1/certificates.proto",
        ],
        &["proto"],
    )?;
    Ok(())
}
