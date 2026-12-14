//! L4 access control on the inbound listener (AccessPolicy).

use plexus_identity::SpiffeId;

use crate::config::{AccessPolicyCfg, AccessRuleCfg, AccessSourceCfg};

fn principal_matches(pattern: &str, peer: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some(prefix) => peer.starts_with(prefix),
        None => pattern == peer,
    }
}

fn source_matches(s: &AccessSourceCfg, peer: Option<&str>, namespace: Option<&str>) -> bool {
    let principal = s.principals.is_empty()
        || peer.is_some_and(|p| s.principals.iter().any(|pat| principal_matches(pat, p)));
    let ns =
        s.namespaces.is_empty() || namespace.is_some_and(|n| s.namespaces.iter().any(|x| x == n));
    principal && ns
}

fn rule_matches(r: &AccessRuleCfg, peer: Option<&str>, namespace: Option<&str>, port: u16) -> bool {
    (r.ports.is_empty() || r.ports.contains(&port))
        && (r.from.is_empty() || r.from.iter().any(|s| source_matches(s, peer, namespace)))
}

/// Decide whether a connection from `peer` (a SPIFFE ID, or `None` for
/// plaintext) to `port` is admitted. A matching DENY refuses; when ALLOW
/// policies exist one of them must match. On refusal, returns the reason.
pub fn authorize(
    policies: &[AccessPolicyCfg],
    peer: Option<&str>,
    port: u16,
) -> Result<(), String> {
    let namespace = peer
        .and_then(|p| p.parse::<SpiffeId>().ok())
        .map(|id| id.namespace);
    let matches = |p: &AccessPolicyCfg| {
        p.rules
            .iter()
            .any(|r| rule_matches(r, peer, namespace.as_deref(), port))
    };
    if let Some(p) = policies.iter().find(|p| p.deny && matches(p)) {
        return Err(format!("denied by {}", p.name));
    }
    let mut allows = policies.iter().filter(|p| !p.deny).peekable();
    if allows.peek().is_none() || allows.any(matches) {
        Ok(())
    } else {
        Err("no ALLOW policy matched".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLIENT: &str = "spiffe://cluster.local/ns/demo/sa/client";
    const OTHER: &str = "spiffe://cluster.local/ns/demo/sa/other";
    const SHOP: &str = "spiffe://cluster.local/ns/shop/sa/web";

    fn policy(deny: bool, rules: Vec<AccessRuleCfg>) -> AccessPolicyCfg {
        AccessPolicyCfg {
            name: "demo/p".into(),
            deny,
            rules,
        }
    }

    fn from(principals: &[&str], namespaces: &[&str], ports: &[u16]) -> AccessRuleCfg {
        AccessRuleCfg {
            from: vec![AccessSourceCfg {
                principals: principals.iter().map(|s| (*s).to_owned()).collect(),
                namespaces: namespaces.iter().map(|s| (*s).to_owned()).collect(),
            }],
            ports: ports.to_vec(),
        }
    }

    /// Scenario: Rule matching handles wildcards, namespaces and plaintext
    #[test]
    fn wildcards_namespaces_and_plaintext() {
        let wildcard = [policy(
            false,
            vec![from(&["spiffe://cluster.local/ns/demo/*"], &[], &[])],
        )];
        assert!(authorize(&wildcard, Some(CLIENT), 80).is_ok());
        assert!(authorize(&wildcard, Some(SHOP), 80).is_err());
        assert!(
            authorize(&wildcard, None, 80).is_err(),
            "plaintext has no identity"
        );

        let by_ns = [policy(false, vec![from(&[], &["shop"], &[])])];
        assert!(authorize(&by_ns, Some(SHOP), 80).is_ok());
        assert!(authorize(&by_ns, Some(CLIENT), 80).is_err());
        assert!(authorize(&by_ns, Some("not-a-spiffe-id"), 80).is_err());

        let port_only = [policy(false, vec![from(&[], &[], &[8080])])];
        assert!(
            authorize(&port_only, None, 8080).is_ok(),
            "rules without identity fields match plaintext"
        );
        assert!(authorize(&port_only, None, 9090).is_err());
    }

    #[test]
    fn deny_wins_and_allow_nothing_denies() {
        assert!(
            authorize(&[], Some(OTHER), 80).is_ok(),
            "no policies admit everything"
        );
        let policies = [
            policy(false, vec![from(&[], &["demo"], &[])]),
            policy(true, vec![from(&[OTHER], &[], &[])]),
        ];
        assert!(authorize(&policies, Some(CLIENT), 80).is_ok());
        assert_eq!(
            authorize(&policies, Some(OTHER), 80),
            Err("denied by demo/p".into())
        );
        assert!(
            authorize(&[policy(false, vec![])], Some(CLIENT), 80).is_err(),
            "ALLOW without rules admits nothing"
        );
        assert!(
            authorize(&[policy(true, vec![])], Some(CLIENT), 80).is_ok(),
            "DENY without rules denies nothing"
        );
        let any_peer = [policy(false, vec![AccessRuleCfg::default()])];
        assert!(
            authorize(&any_peer, None, 80).is_ok(),
            "an empty rule matches everything"
        );
    }
}
