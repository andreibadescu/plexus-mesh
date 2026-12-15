//! Access control on the inbound listener (AccessPolicy): per connection, or
//! per request with HTTP request details.

use http::HeaderMap;
use plexus_identity::SpiffeId;

use crate::config::{AccessPolicyCfg, AccessRuleCfg, AccessSourceCfg};

/// HTTP request details for rules with request fields.
#[derive(Debug, Clone, Copy)]
pub struct RequestAttrs<'a> {
    pub method: &'a str,
    /// The normalized path, without the query.
    pub path: &'a str,
    pub headers: &'a HeaderMap,
    /// `<iss>/<sub>` of a verified JWT.
    pub principal: Option<&'a str>,
}

/// Exact match, `prefix*`, `*suffix` or `*` for any value.
pub fn pattern_matches(pattern: &str, value: &str) -> bool {
    if pattern == "*" {
        true
    } else if let Some(prefix) = pattern.strip_suffix('*') {
        value.starts_with(prefix)
    } else if let Some(suffix) = pattern.strip_prefix('*') {
        value.ends_with(suffix)
    } else {
        pattern == value
    }
}

fn any_match(patterns: &[String], value: &str) -> bool {
    patterns.iter().any(|p| pattern_matches(p, value))
}

/// Without request details (`req` is `None`) `requestPrincipals` is not evaluated.
fn source_matches(
    s: &AccessSourceCfg,
    peer: Option<&str>,
    namespace: Option<&str>,
    req: Option<&RequestAttrs<'_>>,
) -> bool {
    let principal = s.principals.is_empty() || peer.is_some_and(|p| any_match(&s.principals, p));
    let ns =
        s.namespaces.is_empty() || namespace.is_some_and(|n| s.namespaces.iter().any(|x| x == n));
    let request_principal = s.request_principals.is_empty()
        || req.is_none_or(|r| {
            r.principal
                .is_some_and(|p| any_match(&s.request_principals, p))
        });
    principal && ns && request_principal
}

fn request_matches(r: &AccessRuleCfg, req: &RequestAttrs<'_>) -> bool {
    (r.methods.is_empty() || r.methods.iter().any(|m| m.eq_ignore_ascii_case(req.method)))
        && (r.paths.is_empty() || any_match(&r.paths, req.path))
        && r.headers.iter().all(|h| {
            req.headers
                .get_all(h.name.as_str())
                .iter()
                .any(|v| any_match(&h.values, &String::from_utf8_lossy(v.as_bytes())))
        })
}

/// Without request details, a rule with request fields fails closed: an ALLOW
/// rule matches nothing, and a DENY rule ignores its request fields.
fn rule_matches(
    r: &AccessRuleCfg,
    deny: bool,
    peer: Option<&str>,
    namespace: Option<&str>,
    port: u16,
    req: Option<&RequestAttrs<'_>>,
) -> bool {
    if req.is_none() && !deny && r.has_request_fields() {
        return false;
    }
    (r.ports.is_empty() || r.ports.contains(&port))
        && (r.from.is_empty()
            || r.from
                .iter()
                .any(|s| source_matches(s, peer, namespace, req)))
        && req.is_none_or(|q| request_matches(r, q))
}

/// Decide whether a connection or request from `peer` (a SPIFFE ID, or `None`
/// for plaintext) to `port` is admitted. `req` carries the HTTP request details
/// when the request is checked on its own. A matching DENY refuses; when ALLOW
/// policies exist one of them must match. On refusal, returns the reason.
pub fn authorize(
    policies: &[AccessPolicyCfg],
    peer: Option<&str>,
    port: u16,
    req: Option<&RequestAttrs<'_>>,
) -> Result<(), String> {
    let namespace = peer
        .and_then(|p| p.parse::<SpiffeId>().ok())
        .map(|id| id.namespace);
    let matches = |p: &AccessPolicyCfg| {
        p.rules
            .iter()
            .any(|r| rule_matches(r, p.deny, peer, namespace.as_deref(), port, req))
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
                ..Default::default()
            }],
            ports: ports.to_vec(),
            ..Default::default()
        }
    }

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    fn get<'a>(
        path: &'a str,
        headers: &'a HeaderMap,
        principal: Option<&'a str>,
    ) -> RequestAttrs<'a> {
        RequestAttrs {
            method: "GET",
            path,
            headers,
            principal,
        }
    }

    #[test]
    fn request_fields_match_methods_paths_headers_and_principals() {
        let rule = AccessRuleCfg {
            methods: strings(&["GET"]),
            paths: strings(&["/public/*", "*.css", "/exact"]),
            headers: vec![crate::config::HeaderConditionCfg {
                name: "x-tenant".into(),
                values: strings(&["a", "b*"]),
            }],
            ..Default::default()
        };
        let allow = [policy(false, vec![rule])];
        let mut h = HeaderMap::new();
        h.insert("x-tenant", "bx".parse().unwrap());
        assert!(authorize(&allow, Some(CLIENT), 80, Some(&get("/public/a", &h, None))).is_ok());
        assert!(
            authorize(
                &allow,
                Some(CLIENT),
                80,
                Some(&get("/x/site.css", &h, None))
            )
            .is_ok()
        );
        assert!(authorize(&allow, Some(CLIENT), 80, Some(&get("/exact", &h, None))).is_ok());
        assert!(authorize(&allow, Some(CLIENT), 80, Some(&get("/exact/no", &h, None))).is_err());
        let post = RequestAttrs {
            method: "post",
            ..get("/public/a", &h, None)
        };
        assert!(authorize(&allow, Some(CLIENT), 80, Some(&post)).is_err());
        let lower_get = RequestAttrs {
            method: "get",
            ..get("/public/a", &h, None)
        };
        assert!(
            authorize(&allow, Some(CLIENT), 80, Some(&lower_get)).is_ok(),
            "methods compare without case"
        );
        let mut c = HeaderMap::new();
        c.insert("x-tenant", "c".parse().unwrap());
        c.append("x-tenant", "a".parse().unwrap());
        assert!(
            authorize(&allow, None, 80, Some(&get("/public/a", &c, None))).is_ok(),
            "any value of a repeated header may match"
        );
        assert!(
            authorize(
                &allow,
                None,
                80,
                Some(&get("/public/a", &HeaderMap::new(), None))
            )
            .is_err()
        );

        let by_principal = [policy(
            false,
            vec![AccessRuleCfg {
                from: vec![AccessSourceCfg {
                    request_principals: strings(&["https://issuer.example.com/alice"]),
                    ..Default::default()
                }],
                ..Default::default()
            }],
        )];
        let empty = HeaderMap::new();
        let alice = Some("https://issuer.example.com/alice");
        assert!(authorize(&by_principal, None, 80, Some(&get("/", &empty, alice))).is_ok());
        assert!(
            authorize(
                &by_principal,
                None,
                80,
                Some(&get("/", &empty, Some("https://issuer.example.com/bob")))
            )
            .is_err()
        );
        assert!(authorize(&by_principal, None, 80, Some(&get("/", &empty, None))).is_err());
    }

    /// Scenario: Request fields fail closed on connections that are not checked per request
    #[test]
    fn request_fields_fail_closed_without_request_details() {
        let paths = AccessRuleCfg {
            paths: strings(&["/public/*"]),
            ..Default::default()
        };
        assert!(
            authorize(
                &[policy(false, vec![paths.clone()])],
                Some(CLIENT),
                80,
                None
            )
            .is_err(),
            "an ALLOW rule with request fields admits nothing per connection"
        );
        let mut deny_other = from(&[OTHER], &[], &[]);
        deny_other.paths = strings(&["/admin*"]);
        let policies = [policy(true, vec![deny_other])];
        assert!(
            authorize(&policies, Some(OTHER), 80, None).is_err(),
            "a DENY rule with request fields refuses the source it names"
        );
        assert!(authorize(&policies, Some(CLIENT), 80, None).is_ok());
        let deny_principals = [policy(
            true,
            vec![AccessRuleCfg {
                from: vec![AccessSourceCfg {
                    request_principals: strings(&["*"]),
                    ..Default::default()
                }],
                ..Default::default()
            }],
        )];
        assert!(
            authorize(&deny_principals, Some(CLIENT), 80, None).is_err(),
            "requestPrincipals cannot be checked, so the DENY applies to every peer"
        );
        // Per request, the same rules apply only to matching requests.
        let empty = HeaderMap::new();
        assert!(authorize(&policies, Some(OTHER), 80, Some(&get("/", &empty, None))).is_ok());
        assert!(
            authorize(
                &policies,
                Some(OTHER),
                80,
                Some(&get("/admin/x", &empty, None))
            )
            .is_err()
        );
    }

    /// Scenario: Rule matching handles wildcards, namespaces and plaintext
    #[test]
    fn wildcards_namespaces_and_plaintext() {
        let wildcard = [policy(
            false,
            vec![from(&["spiffe://cluster.local/ns/demo/*"], &[], &[])],
        )];
        assert!(authorize(&wildcard, Some(CLIENT), 80, None).is_ok());
        assert!(authorize(&wildcard, Some(SHOP), 80, None).is_err());
        assert!(
            authorize(&wildcard, None, 80, None).is_err(),
            "plaintext has no identity"
        );

        let by_ns = [policy(false, vec![from(&[], &["shop"], &[])])];
        assert!(authorize(&by_ns, Some(SHOP), 80, None).is_ok());
        assert!(authorize(&by_ns, Some(CLIENT), 80, None).is_err());
        assert!(authorize(&by_ns, Some("not-a-spiffe-id"), 80, None).is_err());

        let port_only = [policy(false, vec![from(&[], &[], &[8080])])];
        assert!(
            authorize(&port_only, None, 8080, None).is_ok(),
            "rules without identity fields match plaintext"
        );
        assert!(authorize(&port_only, None, 9090, None).is_err());
    }

    #[test]
    fn deny_wins_and_allow_nothing_denies() {
        assert!(
            authorize(&[], Some(OTHER), 80, None).is_ok(),
            "no policies admit everything"
        );
        let policies = [
            policy(false, vec![from(&[], &["demo"], &[])]),
            policy(true, vec![from(&[OTHER], &[], &[])]),
        ];
        assert!(authorize(&policies, Some(CLIENT), 80, None).is_ok());
        assert_eq!(
            authorize(&policies, Some(OTHER), 80, None),
            Err("denied by demo/p".into())
        );
        assert!(
            authorize(&[policy(false, vec![])], Some(CLIENT), 80, None).is_err(),
            "ALLOW without rules admits nothing"
        );
        assert!(
            authorize(&[policy(true, vec![])], Some(CLIENT), 80, None).is_ok(),
            "DENY without rules denies nothing"
        );
        let any_peer = [policy(false, vec![AccessRuleCfg::default()])];
        assert!(
            authorize(&any_peer, None, 80, None).is_ok(),
            "an empty rule matches everything"
        );
    }
}
