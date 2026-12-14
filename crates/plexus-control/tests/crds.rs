//! Scenario: Generated CRDs match committed manifests

#[test]
fn generated_crds_match_committed_manifests() {
    let committed = include_str!("../../../deploy/crds.yaml");
    let generated = plexus_control::crd::manifests().unwrap();
    assert!(
        committed == generated,
        "deploy/crds.yaml is stale; regenerate with `cargo run -p plexus-control -- crds > deploy/crds.yaml`"
    );
}
