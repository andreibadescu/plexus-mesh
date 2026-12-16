//! Scenarios: Workflows pin every action by commit, An action pinned by tag
//! fails the check, A job without its own permissions fails the check
//!
//! The GitHub workflows run with the repository's token and, for releases,
//! sign with its identity. Every action they use is pinned by full commit
//! SHA with its version in a comment, the workflows grant nothing by default
//! and every job lists the permissions it uses. actionlint checks the rest.

use std::path::Path;

use serde_yaml::Value;

/// `owner/repo[/path]@<40 lowercase hex digits>`: an action at one commit.
fn pinned(uses: &str) -> bool {
    let Some((action, rev)) = uses.rsplit_once('@') else {
        return false;
    };
    let parts: Vec<&str> = action.split('/').collect();
    rev.len() == 40
        && rev.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        && parts.len() >= 2
        && parts.iter().all(|p| {
            !p.is_empty()
                && p.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        })
}

/// Everything wrong with one workflow file, each naming the file.
fn violations(name: &str, text: &str) -> Vec<String> {
    let doc: Value = match serde_yaml::from_str(text) {
        Ok(doc) => doc,
        Err(e) => return vec![format!("{name}: not YAML: {e}")],
    };
    let mut out = Vec::new();
    match doc.get("permissions") {
        Some(Value::Mapping(m)) if m.is_empty() => {}
        _ => out.push(format!("{name}: top-level permissions must be {{}}")),
    }
    let Some(jobs) = doc.get("jobs").and_then(Value::as_mapping) else {
        out.push(format!("{name}: no jobs"));
        return out;
    };
    for (job, spec) in jobs {
        let job = job.as_str().unwrap_or("?");
        if !matches!(spec.get("permissions"), Some(Value::Mapping(_))) {
            out.push(format!("{name}: job {job} has no permissions of its own"));
        }
        let steps = spec.get("steps").and_then(Value::as_sequence);
        let uses = spec
            .get("uses")
            .into_iter()
            .chain(steps.into_iter().flatten().filter_map(|s| s.get("uses")));
        for u in uses {
            let u = u.as_str().unwrap_or("");
            if !pinned(u) {
                out.push(format!(
                    "{name}: job {job} uses {u}, not pinned by commit SHA"
                ));
            }
        }
    }
    // Comments are not in the parsed document: check the lines themselves.
    for line in text.lines() {
        let t = line.trim_start();
        let t = t.strip_prefix("- ").unwrap_or(t).trim_start();
        let Some(rest) = t.strip_prefix("uses:") else {
            continue;
        };
        let rest = rest.trim();
        let ok = rest
            .split_once(" # ")
            .is_some_and(|(u, c)| pinned(u.trim()) && c.trim().starts_with('v'));
        if !ok {
            out.push(format!(
                "{name}: `{rest}` needs a commit SHA and a version comment"
            ));
        }
    }
    out
}

#[test]
fn workflows_pin_every_action_and_grant_only_job_permissions() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/workflows");
    let mut names = Vec::new();
    let mut found = Vec::new();
    for entry in std::fs::read_dir(&dir).expect("read .github/workflows") {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if name.ends_with(".yml") || name.ends_with(".yaml") {
            found.extend(violations(&name, &std::fs::read_to_string(&path).unwrap()));
            names.push(name);
        }
    }
    names.sort();
    assert_eq!(names, ["release.yml", "verify.yml"]);
    assert!(found.is_empty(), "{found:#?}");
}

const GOOD: &str = "
on: push
permissions: {}
jobs:
  a:
    runs-on: ubuntu-24.04
    permissions:
      contents: read # check out
    steps:
      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7.0.1
      - run: true
";

#[test]
fn a_pinned_workflow_passes() {
    assert_eq!(violations("good.yml", GOOD), Vec::<String>::new());
}

#[test]
fn an_action_pinned_by_tag_fails() {
    let text = GOOD.replace(
        "actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7.0.1",
        "actions/checkout@v7",
    );
    let found = violations("tag.yml", &text);
    assert!(
        found
            .iter()
            .any(|v| v == "tag.yml: job a uses actions/checkout@v7, not pinned by commit SHA"),
        "{found:?}"
    );
    for uses in [
        "actions/checkout@main",
        "actions/checkout@3D3C42E5AAC5BA805825DA76410C181273BA90B1",
        "actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b",
        "./local-action",
        "docker://alpine:3",
        "checkout@3d3c42e5aac5ba805825da76410c181273ba90b1",
    ] {
        assert!(!pinned(uses), "{uses}");
    }
}

#[test]
fn an_action_without_a_version_comment_fails() {
    let text = GOOD.replace(" # v7.0.1", "");
    assert_eq!(
        violations("bare.yml", &text),
        [
            "bare.yml: `actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1` needs a commit SHA and a version comment"
        ]
    );
}

#[test]
fn a_job_without_its_own_permissions_fails() {
    let text = GOOD.replace("    permissions:\n      contents: read # check out\n", "");
    assert_eq!(
        violations("job.yml", &text),
        ["job.yml: job a has no permissions of its own"]
    );
    let text = GOOD.replace("permissions: {}", "permissions:\n  contents: write");
    assert_eq!(
        violations("top.yml", &text),
        ["top.yml: top-level permissions must be {}"]
    );
    let text = GOOD.replace("permissions: {}", "permissions: write-all");
    assert_eq!(
        violations("all.yml", &text),
        ["all.yml: top-level permissions must be {}"]
    );
}
