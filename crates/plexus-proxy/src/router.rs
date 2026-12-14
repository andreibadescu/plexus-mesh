//! Virtual host and route selection.

use http::HeaderMap;

use crate::config::{PathMatch, Route, RouteAction, RouteTable, VirtualHost};

/// Pick the virtual host for `authority` (`host` or `host:port`): exact match
/// with port, exact match without port, longest `*.suffix`, then `*`.
pub fn virtual_host<'a>(table: &'a RouteTable, authority: &str) -> Option<&'a VirtualHost> {
    let authority = authority.to_ascii_lowercase();
    let host = strip_port(&authority);
    let find = |name: &str| {
        table
            .virtual_hosts
            .iter()
            .find(|vh| vh.domains.iter().any(|d| d == name))
    };
    if let Some(vh) = find(&authority).or_else(|| find(host)) {
        return Some(vh);
    }
    let mut best: Option<(&VirtualHost, usize)> = None;
    for vh in &table.virtual_hosts {
        for d in &vh.domains {
            if let Some(suffix) = d.strip_prefix('*')
                && !suffix.is_empty()
                && host.ends_with(suffix)
                && best.is_none_or(|(_, len)| suffix.len() > len)
            {
                best = Some((vh, suffix.len()));
            }
        }
    }
    best.map(|(vh, _)| vh).or_else(|| find("*"))
}

fn strip_port(authority: &str) -> &str {
    if authority.starts_with('[') {
        // [v6]:port
        return authority
            .split_once(']')
            .map_or(authority, |(h, _)| h.trim_start_matches('['));
    }
    match authority.rsplit_once(':') {
        Some((h, p)) if p.bytes().all(|b| b.is_ascii_digit()) && !h.contains(':') => h,
        _ => authority,
    }
}

/// First route of `vh` that matches the path and headers.
pub fn route<'a>(vh: &'a VirtualHost, path: &str, headers: &HeaderMap) -> Option<&'a Route> {
    vh.routes.iter().find(|r| {
        let path_ok = match &r.path {
            PathMatch::Exact(p) => path == p,
            PathMatch::Prefix(p) => path.starts_with(p.as_str()),
        };
        path_ok
            && r.headers
                .iter()
                .all(|h| match (headers.get(&h.name), &h.exact) {
                    (Some(v), Some(want)) => v.as_bytes() == want.as_bytes(),
                    (Some(_), None) => true,
                    (None, _) => false,
                })
    })
}

/// Weighted random choice among the action's clusters. `roll` is in `0..total_weight`.
pub fn pick_cluster(action: &RouteAction, roll: u32) -> &str {
    let mut acc = 0;
    for (name, w) in &action.clusters {
        acc += *w;
        if roll < acc {
            return name;
        }
    }
    // Unreachable for validated configs (total_weight > 0); fall back to the last one.
    action.clusters.last().map_or("", |(n, _)| n.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{HeaderMatch, RetryPolicy};

    fn action(clusters: &[(&str, u32)]) -> RouteAction {
        RouteAction {
            clusters: clusters.iter().map(|(c, w)| ((*c).into(), *w)).collect(),
            total_weight: clusters.iter().map(|(_, w)| w).sum(),
            timeout: None,
            retry: RetryPolicy::default(),
        }
    }

    fn vh(name: &str, domains: &[&str], routes: Vec<Route>) -> VirtualHost {
        VirtualHost {
            name: name.into(),
            domains: domains.iter().map(|d| (*d).into()).collect(),
            routes,
        }
    }

    fn table() -> RouteTable {
        RouteTable {
            name: "rt".into(),
            virtual_hosts: vec![
                vh("exact", &["reviews", "reviews:9080"], vec![]),
                vh("wild", &["*.example.com"], vec![]),
                vh("deeper", &["*.api.example.com"], vec![]),
                vh("any", &["*"], vec![]),
            ],
        }
    }

    #[test]
    fn host_selection_order() {
        let t = table();
        let name = |a: &str| virtual_host(&t, a).map(|v| v.name.clone());
        assert_eq!(name("reviews:9080").as_deref(), Some("exact"));
        assert_eq!(name("REVIEWS:1234").as_deref(), Some("exact"));
        assert_eq!(name("a.example.com").as_deref(), Some("wild"));
        assert_eq!(name("v1.api.example.com:443").as_deref(), Some("deeper"));
        assert_eq!(name("other").as_deref(), Some("any"));
        let no_default = RouteTable {
            name: "rt".into(),
            virtual_hosts: vec![vh("exact", &["reviews"], vec![])],
        };
        assert!(virtual_host(&no_default, "unknown").is_none());
    }

    #[test]
    fn path_and_header_matching() {
        let r = |path: PathMatch, headers: Vec<HeaderMatch>, c: &str| Route {
            path,
            headers,
            action: action(&[(c, 1)]),
        };
        let v = vh(
            "v",
            &["*"],
            vec![
                r(
                    PathMatch::Prefix("/api".into()),
                    vec![HeaderMatch {
                        name: "x-version".into(),
                        exact: Some("v2".into()),
                    }],
                    "b",
                ),
                r(PathMatch::Exact("/health".into()), vec![], "h"),
                r(PathMatch::Prefix("/".into()), vec![], "a"),
            ],
        );
        let mut h = HeaderMap::new();
        let pick = |p: &str, h: &HeaderMap| route(&v, p, h).map(|r| r.action.clusters[0].0.clone());
        assert_eq!(pick("/api/items", &h).as_deref(), Some("a"));
        h.insert("x-version", "v2".parse().unwrap());
        assert_eq!(pick("/api/items", &h).as_deref(), Some("b"));
        h.insert("x-version", "v3".parse().unwrap());
        assert_eq!(pick("/api/items", &h).as_deref(), Some("a"));
        assert_eq!(pick("/health", &h).as_deref(), Some("h"));
        assert_eq!(pick("/healthz", &h).as_deref(), Some("a"));
    }

    #[test]
    fn weighted_pick_boundaries() {
        let a = action(&[("v1", 80), ("v2", 20)]);
        assert_eq!(pick_cluster(&a, 0), "v1");
        assert_eq!(pick_cluster(&a, 79), "v1");
        assert_eq!(pick_cluster(&a, 80), "v2");
        assert_eq!(pick_cluster(&a, 99), "v2");
    }
}
