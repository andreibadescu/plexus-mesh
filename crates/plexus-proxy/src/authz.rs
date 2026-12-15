//! Access control on the inbound listener (AccessPolicy): per connection, or
//! per request with HTTP request details.

use http::HeaderMap;
use plexus_identity::SpiffeId;
use serde::Serialize;

use crate::config::{AccessPolicyCfg, AccessRuleCfg, AccessSourceCfg};

/// The issuer and subject of a verified JWT.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestPrincipal<'a> {
    pub issuer: &'a str,
    pub subject: &'a str,
}

/// HTTP request details for rules with request fields.
#[derive(Debug, Clone, Copy)]
pub struct RequestAttrs<'a> {
    pub method: &'a str,
    /// The normalized path, without the query.
    pub path: &'a str,
    pub headers: &'a HeaderMap,
    /// Set for a verified JWT with a subject.
    pub principal: Option<RequestPrincipal<'a>>,
    /// The Host without its port, lowercase; empty without a Host.
    pub host: &'a str,
}

/// What a check knows beyond the peer and the port.
#[derive(Debug, Clone, Copy)]
enum Details<'a> {
    /// Nothing: a connection.
    Connection,
    /// The destination host of a tunnel at an egress listener.
    Tunnel(&'a str),
    /// An HTTP request checked on its own.
    Request(&'a RequestAttrs<'a>),
}

impl<'a> Details<'a> {
    fn request(self) -> Option<&'a RequestAttrs<'a>> {
        match self {
            Self::Request(r) => Some(r),
            _ => None,
        }
    }

    fn host(self) -> Option<&'a str> {
        match self {
            Self::Connection => None,
            Self::Tunnel(h) => Some(h),
            Self::Request(r) => Some(r.host),
        }
    }
}

/// A `requestPrincipals` pattern, resolved against the workload's trusted issuers
/// so that it names one issuer even when one issuer is a prefix of another.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PrincipalPattern {
    /// `*`: any verified token with a subject.
    Any,
    /// A trusted issuer, and a pattern for the subject.
    Issuer { issuer: String, subject: String },
    /// A pattern that names no trusted issuer, matched against `<iss>/<sub>`.
    Joined(String),
}

impl PrincipalPattern {
    /// A pattern that starts with a trusted issuer followed by `/` names the
    /// longest such issuer; the rest of it matches the subject.
    pub fn resolve<'a>(pattern: &str, issuers: impl IntoIterator<Item = &'a str>) -> Self {
        if pattern == "*" {
            return Self::Any;
        }
        issuers
            .into_iter()
            .filter_map(|i| {
                let rest = pattern.strip_prefix(i)?.strip_prefix('/')?;
                Some((i, rest))
            })
            .max_by_key(|(i, _)| i.len())
            .map_or_else(
                || Self::Joined(pattern.to_owned()),
                |(issuer, subject)| Self::Issuer {
                    issuer: issuer.to_owned(),
                    subject: subject.to_owned(),
                },
            )
    }

    pub fn matches(&self, p: RequestPrincipal<'_>) -> bool {
        match self {
            Self::Any => true,
            Self::Issuer { issuer, subject } => {
                issuer == p.issuer && pattern_matches(subject, p.subject)
            }
            Self::Joined(pattern) => {
                pattern_matches(pattern, &format!("{}/{}", p.issuer, p.subject))
            }
        }
    }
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

/// A lowercase host pattern: exact, `*.suffix` (a longer host ending in
/// `.suffix`) or `*` for any host.
pub fn host_matches(pattern: &str, host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    pattern == "*"
        || pattern == host
        || pattern.strip_prefix('*').is_some_and(|suffix| {
            suffix.starts_with('.') && host.len() > suffix.len() && host.ends_with(suffix)
        })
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
                .is_some_and(|p| s.request_principals.iter().any(|x| x.matches(p)))
        });
    principal && ns && request_principal
}

/// Applications read a header sent on several lines, or as a comma-separated
/// list, in different ways: the first line, the last, the combined value or the
/// elements. An ALLOW condition matches only the combined value (the lines
/// joined with `, `, RFC 9110 section 5.3), so a single line behaves as written
/// and extra lines never help. A DENY condition also matches any line and any
/// trimmed comma-separated element, so no reading slips past it.
fn header_matches(values: &[String], headers: &HeaderMap, name: &str, deny: bool) -> bool {
    let lines: Vec<_> = headers
        .get_all(name)
        .iter()
        .map(|v| String::from_utf8_lossy(v.as_bytes()))
        .collect();
    if lines.is_empty() {
        return false;
    }
    if any_match(values, &lines.join(", ")) {
        return true;
    }
    deny && lines
        .iter()
        .any(|l| any_match(values, l) || l.split(',').any(|e| any_match(values, e.trim())))
}

fn request_matches(r: &AccessRuleCfg, deny: bool, req: &RequestAttrs<'_>) -> bool {
    (r.methods.is_empty() || r.methods.iter().any(|m| m.eq_ignore_ascii_case(req.method)))
        && (r.paths.is_empty() || any_match(&r.paths, req.path))
        && r.headers
            .iter()
            .all(|h| header_matches(&h.values, req.headers, &h.name, deny))
}

/// Fields a check cannot see fail closed: an ALLOW rule that names them
/// matches nothing, and a DENY rule ignores them. Connections and tunnels have
/// no methods, paths, headers or request principals; connections have no host.
fn rule_matches(
    r: &AccessRuleCfg,
    deny: bool,
    peer: Option<&str>,
    namespace: Option<&str>,
    port: u16,
    details: Details<'_>,
) -> bool {
    let req = details.request();
    let host = details.host();
    let unknown = (req.is_none() && r.has_http_fields()) || (host.is_none() && !r.hosts.is_empty());
    if unknown && !deny {
        return false;
    }
    (r.ports.is_empty() || r.ports.contains(&port))
        && (r.from.is_empty()
            || r.from
                .iter()
                .any(|s| source_matches(s, peer, namespace, req)))
        && req.is_none_or(|q| request_matches(r, deny, q))
        && host.is_none_or(|h| r.hosts.is_empty() || r.hosts.iter().any(|p| host_matches(p, h)))
}

fn decide(
    policies: &[AccessPolicyCfg],
    peer: Option<&str>,
    port: u16,
    details: Details<'_>,
) -> Result<(), String> {
    let namespace = peer
        .and_then(|p| p.parse::<SpiffeId>().ok())
        .map(|id| id.namespace);
    let matches = |p: &AccessPolicyCfg| {
        p.rules
            .iter()
            .any(|r| rule_matches(r, p.deny, peer, namespace.as_deref(), port, details))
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
    decide(
        policies,
        peer,
        port,
        req.map_or(Details::Connection, Details::Request),
    )
}

/// Decide whether a tunnel from `peer` to `host` on `port` is admitted at an
/// egress listener.
pub fn authorize_tunnel(
    policies: &[AccessPolicyCfg],
    peer: Option<&str>,
    port: u16,
    host: &str,
) -> Result<(), String> {
    decide(policies, peer, port, Details::Tunnel(host))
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
        principal: Option<RequestPrincipal<'a>>,
    ) -> RequestAttrs<'a> {
        RequestAttrs {
            method: "GET",
            path,
            headers,
            principal,
            host: "",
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
            authorize(&allow, None, 80, Some(&get("/public/a", &c, None))).is_err(),
            "a repeated header matches by its combined value"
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

        let by_principal = [principal_policy(
            &["https://issuer.example.com/alice"],
            &[ISSUER],
        )];
        let empty = HeaderMap::new();
        let alice = Some(token(ISSUER, "alice"));
        assert!(authorize(&by_principal, None, 80, Some(&get("/", &empty, alice))).is_ok());
        assert!(
            authorize(
                &by_principal,
                None,
                80,
                Some(&get("/", &empty, Some(token(ISSUER, "bob"))))
            )
            .is_err()
        );
        assert!(authorize(&by_principal, None, 80, Some(&get("/", &empty, None))).is_err());
    }

    /// Scenario: Repeated header lines cannot satisfy ALLOW or evade DENY
    #[test]
    fn repeated_header_lines_cannot_satisfy_allow_or_evade_deny() {
        let condition = |name: &str, value: &str| AccessRuleCfg {
            headers: vec![crate::config::HeaderConditionCfg {
                name: name.into(),
                values: strings(&[value]),
            }],
            ..Default::default()
        };
        let headers = |name: &str, lines: &[&str]| {
            let mut h = HeaderMap::new();
            for l in lines {
                h.append(
                    http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                    l.parse().unwrap(),
                );
            }
            h
        };
        let check = |policies: &[AccessPolicyCfg], h: &HeaderMap| {
            authorize(policies, None, 80, Some(&get("/", h, None))).is_ok()
        };

        let allow = [policy(false, vec![condition("x-tenant", "a")])];
        assert!(check(&allow, &headers("x-tenant", &["a"])));
        assert!(!check(&allow, &headers("x-tenant", &["a", "a"])));
        assert!(!check(&allow, &headers("x-tenant", &["a", "b"])));
        assert!(!check(&allow, &headers("x-tenant", &["b", "a"])));
        let joined = [policy(false, vec![condition("x-tenant", "a, b")])];
        assert!(
            check(&joined, &headers("x-tenant", &["a", "b"])),
            "the combined value"
        );
        let agent = [policy(false, vec![condition("user-agent", "Mozilla/*")])];
        assert!(
            check(
                &agent,
                &headers("user-agent", &["Mozilla/5.0 (KHTML, like Gecko)"])
            ),
            "commas inside one line stay part of the value"
        );

        let deny = [policy(true, vec![condition("x-role", "admin")])];
        assert!(check(&deny, &headers("x-role", &["user"])));
        assert!(check(&deny, &HeaderMap::new()));
        assert!(!check(&deny, &headers("x-role", &["admin"])));
        assert!(!check(&deny, &headers("x-role", &["user, admin"])));
        assert!(!check(&deny, &headers("x-role", &["user,admin"])));
        assert!(!check(&deny, &headers("x-role", &["user", "admin"])));
        assert!(!check(&deny, &headers("x-role", &["admin", "user"])));
        let deny_joined = [policy(true, vec![condition("x-role", "a, b")])];
        assert!(!check(&deny_joined, &headers("x-role", &["a", "b"])));
    }

    const ISSUER: &str = "https://issuer.example.com";

    fn token<'a>(issuer: &'a str, subject: &'a str) -> RequestPrincipal<'a> {
        RequestPrincipal { issuer, subject }
    }

    fn principal_policy(patterns: &[&str], issuers: &[&str]) -> AccessPolicyCfg {
        policy(
            false,
            vec![AccessRuleCfg {
                from: vec![AccessSourceCfg {
                    request_principals: patterns
                        .iter()
                        .map(|p| PrincipalPattern::resolve(p, issuers.iter().copied()))
                        .collect(),
                    ..Default::default()
                }],
                ..Default::default()
            }],
        )
    }

    /// Scenario: Request principals name one issuer
    #[test]
    fn request_principals_name_one_issuer() {
        let issuers = ["https://a", "https://a/b"];
        assert_eq!(
            PrincipalPattern::resolve("https://a/b/admin", issuers),
            PrincipalPattern::Issuer {
                issuer: "https://a/b".into(),
                subject: "admin".into()
            }
        );
        let admin = [principal_policy(&["https://a/b/admin"], &issuers)];
        let empty = HeaderMap::new();
        let check = |policies: &[AccessPolicyCfg], p: RequestPrincipal<'_>| {
            authorize(policies, None, 80, Some(&get("/", &empty, Some(p)))).is_ok()
        };
        assert!(check(&admin, token("https://a/b", "admin")));
        assert!(
            !check(&admin, token("https://a", "b/admin")),
            "the same <iss>/<sub> string from the shorter issuer"
        );
        // A wildcard subject stays within its issuer.
        let any_of_a = [principal_policy(&["https://a/*"], &issuers)];
        assert!(check(&any_of_a, token("https://a", "b/admin")));
        assert!(!check(&any_of_a, token("https://a/b", "admin")));
        // With only the shorter issuer trusted, the pattern names it.
        let only_a = [principal_policy(&["https://a/b/admin"], &["https://a"])];
        assert!(check(&only_a, token("https://a", "b/admin")));
        // Patterns that name no trusted issuer match the joined form.
        let suffix = [principal_policy(&["*/admin"], &issuers)];
        assert!(check(&suffix, token("https://a/b", "admin")));
        assert!(!check(&suffix, token("https://a/b", "root")));
    }

    /// Scenario: Tokens without a subject carry no request principal
    #[test]
    fn tokens_without_a_subject_match_no_request_principal() {
        let rules = [principal_policy(&[&format!("{ISSUER}/*"), "*"], &[ISSUER])];
        let empty = HeaderMap::new();
        assert!(
            authorize(&rules, None, 80, Some(&get("/", &empty, None))).is_err(),
            "no principal matches neither <iss>/* nor *"
        );
        assert!(
            authorize(
                &rules,
                None,
                80,
                Some(&get("/", &empty, Some(token(ISSUER, "a"))))
            )
            .is_ok()
        );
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
                    request_principals: vec![PrincipalPattern::Any],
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

    /// Scenario: Host conditions match requests and tunnels
    #[test]
    fn host_conditions_match_requests_and_tunnels() {
        let hosts = |h: &[&str]| AccessRuleCfg {
            hosts: strings(h),
            ..Default::default()
        };
        let allow = [policy(
            false,
            vec![hosts(&["api.example.com", "*.example.org"])],
        )];
        let empty = HeaderMap::new();
        let host = crate::egress::host_of("API.Example.com:8080").unwrap();
        let request = |host: &'static str| RequestAttrs {
            host,
            ..get("/", &empty, None)
        };
        let with_port = RequestAttrs {
            host: &host,
            ..get("/", &empty, None)
        };
        assert!(authorize(&allow, None, 80, Some(&with_port)).is_ok());
        assert!(authorize(&allow, None, 80, Some(&request("a.b.example.org"))).is_ok());
        for refused in ["example.org", "evilexample.org", "api.example.com.evil", ""] {
            assert!(
                authorize(&allow, None, 80, Some(&request(refused))).is_err(),
                "{refused:?}"
            );
        }
        assert!(authorize_tunnel(&allow, Some(CLIENT), 443, "api.example.com").is_ok());
        assert!(authorize_tunnel(&allow, Some(CLIENT), 443, "API.EXAMPLE.COM").is_ok());
        assert!(authorize_tunnel(&allow, Some(CLIENT), 443, "other.example.com").is_err());
        let any = [policy(false, vec![hosts(&["*"])])];
        assert!(authorize_tunnel(&any, Some(CLIENT), 443, "anything.test").is_ok());

        // Tunnels carry no paths: an ALLOW rule with one admits none, and a
        // DENY rule with one refuses tunnels to its hosts.
        let with_path = AccessRuleCfg {
            paths: strings(&["/public/*"]),
            ..hosts(&["api.example.com"])
        };
        let allow_path = [policy(false, vec![with_path.clone()])];
        assert!(authorize_tunnel(&allow_path, Some(CLIENT), 443, "api.example.com").is_err());
        let deny_path = [
            policy(true, vec![with_path]),
            policy(false, vec![hosts(&["*"])]),
        ];
        assert!(authorize_tunnel(&deny_path, Some(CLIENT), 443, "api.example.com").is_err());
        assert!(authorize_tunnel(&deny_path, Some(CLIENT), 443, "other.example.com").is_ok());

        // Connections have no host: an ALLOW rule with hosts matches nothing,
        // and a DENY rule with hosts refuses.
        assert!(authorize(&allow, Some(CLIENT), 80, None).is_err());
        let deny_hosts = [policy(true, vec![hosts(&["api.example.com"])])];
        assert!(authorize(&deny_hosts, Some(CLIENT), 80, None).is_err());
        assert!(authorize_tunnel(&deny_hosts, Some(CLIENT), 443, "other.example.com").is_ok());
        assert!(hosts(&["a"]).has_request_fields());
        assert!(!hosts(&["a"]).has_http_fields());
    }
}
