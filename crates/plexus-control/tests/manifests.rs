//! Scenario: Only the node proxy manifest uses the host network
//!
//! Trivy's KSV-0009 (host network) is accepted in `.trivyignore.yaml` for
//! `deploy/plexus-node.yaml` only, so `./check security` flags the host
//! network in any other manifest. This test keeps the same rule in every
//! `./check`, without Trivy.

use std::path::{Path, PathBuf};

fn yaml_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("read the directory") {
        let path = entry.expect("read the directory entry").path();
        let name = path.file_name().expect("entry name").to_string_lossy();
        if path.is_dir() {
            if !name.starts_with('.') && name != "node_modules" && name != "target" {
                yaml_files(&path, out);
            }
        } else if name.ends_with(".yaml") || name.ends_with(".yml") {
            out.push(path);
        }
    }
}

/// Lines that set `hostNetwork: true`, comments removed.
fn host_network_lines(text: &str) -> usize {
    text.lines()
        .map(|l| l.split('#').next().unwrap_or(""))
        .filter(|l| {
            l.split_whitespace()
                .collect::<String>()
                .contains("hostNetwork:true")
        })
        .count()
}

#[test]
fn only_the_node_proxy_manifest_uses_the_host_network() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files = Vec::new();
    yaml_files(&root, &mut files);
    assert!(
        files.len() >= 5,
        "expected the deploy and kind manifests, found {files:?}"
    );
    let mut found = Vec::new();
    for f in &files {
        let n = host_network_lines(&std::fs::read_to_string(f).unwrap());
        if n > 0 {
            let rel = f
                .strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            found.push((rel, n));
        }
    }
    assert_eq!(found, [("deploy/plexus-node.yaml".to_string(), 1)]);
}

#[test]
fn host_network_lines_ignore_comments_and_spacing() {
    assert_eq!(host_network_lines("hostNetwork: true\n"), 1);
    assert_eq!(host_network_lines("spec: { hostNetwork:  true }\n"), 1);
    assert_eq!(host_network_lines("# hostNetwork: true\n"), 0);
    assert_eq!(host_network_lines("hostNetwork: false\n"), 0);
}
