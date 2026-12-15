//! Workload authentication: Kubernetes TokenReview or a static token file.

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result};
use serde::Deserialize;
use tonic::Status;

/// Audience projected tokens must carry.
pub const AUDIENCE: &str = "plexus-mesh";

/// An authenticated workload: namespace and service account, and the node of
/// the pod a token is bound to, when known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workload {
    pub namespace: String,
    pub service_account: String,
    pub node: Option<String>,
}

#[tonic::async_trait]
pub trait Authenticator: Send + Sync {
    async fn authenticate(&self, token: &str) -> Result<Workload, Status>;
}

/// Extract and authenticate the bearer token of a gRPC call.
pub async fn authenticate<T>(
    auth: &dyn Authenticator,
    req: &tonic::Request<T>,
) -> Result<Workload, Status> {
    let token = req
        .metadata()
        .get(plexus_api::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .filter(|t| !t.is_empty())
        .ok_or_else(|| Status::unauthenticated("missing bearer token"))?;
    auth.authenticate(token).await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TokenFile {
    tokens: Vec<TokenEntry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TokenEntry {
    token: String,
    namespace: String,
    service_account: String,
    /// The node the token is bound to.
    #[serde(default)]
    node: Option<String>,
}

/// Fixed tokens for local mode and tests.
#[derive(Debug, Default)]
pub struct StaticTokens(HashMap<String, Workload>);

impl StaticTokens {
    pub fn load(path: &Path) -> Result<Self> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        let file: TokenFile =
            serde_yaml::from_str(&text).with_context(|| format!("parse {}", path.display()))?;
        Ok(Self(
            file.tokens
                .into_iter()
                .map(|t| {
                    (
                        t.token,
                        Workload {
                            namespace: t.namespace,
                            service_account: t.service_account,
                            node: t.node.filter(|n| !n.is_empty()),
                        },
                    )
                })
                .collect(),
        ))
    }
}

#[tonic::async_trait]
impl Authenticator for StaticTokens {
    async fn authenticate(&self, token: &str) -> Result<Workload, Status> {
        self.0
            .get(token)
            .cloned()
            .ok_or_else(|| Status::unauthenticated("unknown token"))
    }
}

/// Kubernetes TokenReview with the `plexus-mesh` audience.
pub struct TokenReviewer(pub kube::Client);

#[tonic::async_trait]
impl Authenticator for TokenReviewer {
    async fn authenticate(&self, token: &str) -> Result<Workload, Status> {
        use k8s_openapi::api::authentication::v1::{TokenReview, TokenReviewSpec};
        let review = TokenReview {
            spec: TokenReviewSpec {
                token: Some(token.to_owned()),
                audiences: Some(vec![AUDIENCE.to_owned()]),
            },
            ..Default::default()
        };
        let api: kube::Api<TokenReview> = kube::Api::all(self.0.clone());
        let result = api
            .create(&kube::api::PostParams::default(), &review)
            .await
            .map_err(|e| Status::unavailable(format!("token review failed: {e}")))?;
        let status = result
            .status
            .ok_or_else(|| Status::unauthenticated("token review without status"))?;
        if status.authenticated != Some(true)
            || !status
                .audiences
                .unwrap_or_default()
                .iter()
                .any(|a| a == AUDIENCE)
        {
            return Err(Status::unauthenticated("token rejected"));
        }
        reviewed_workload(status.user.unwrap_or_default())
    }
}

/// User extra key under which TokenReview returns the node of the pod a token
/// is bound to (Kubernetes 1.32, on by default since 1.30).
pub const NODE_NAME_EXTRA: &str = "authentication.kubernetes.io/node-name";

/// The workload of an authenticated TokenReview user: its service account, and
/// its node when the user extra holds exactly one non-empty node name.
pub fn reviewed_workload(
    user: k8s_openapi::api::authentication::v1::UserInfo,
) -> Result<Workload, Status> {
    let username = user.username.unwrap_or_default();
    let Some((ns, sa)) = username
        .strip_prefix("system:serviceaccount:")
        .and_then(|r| r.split_once(':'))
        .filter(|(ns, sa)| !ns.is_empty() && !sa.is_empty())
    else {
        return Err(Status::permission_denied(
            "token does not belong to a service account",
        ));
    };
    let node = match user
        .extra
        .as_ref()
        .and_then(|e| e.get(NODE_NAME_EXTRA))
        .map(Vec::as_slice)
    {
        Some([node]) if !node.is_empty() => Some(node.clone()),
        _ => None,
    };
    Ok(Workload {
        namespace: ns.to_owned(),
        service_account: sa.to_owned(),
        node,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use k8s_openapi::api::authentication::v1::UserInfo;

    fn user(name: &str, nodes: Option<Vec<&str>>) -> UserInfo {
        UserInfo {
            username: Some(name.into()),
            extra: nodes.map(|n| {
                [
                    (
                        NODE_NAME_EXTRA.to_owned(),
                        n.into_iter().map(str::to_owned).collect(),
                    ),
                    (
                        "authentication.kubernetes.io/pod-name".to_owned(),
                        vec!["plexus-node-x".to_owned()],
                    ),
                ]
                .into()
            }),
            ..Default::default()
        }
    }

    /// Scenario: TokenReview's node claim binds a node proxy
    #[test]
    fn tokenreview_node_claim_binds_a_node_proxy() {
        let w = reviewed_workload(user(
            "system:serviceaccount:plexus-system:plexus-node",
            Some(vec!["worker-1"]),
        ))
        .unwrap();
        assert_eq!(
            w,
            Workload {
                namespace: "plexus-system".into(),
                service_account: "plexus-node".into(),
                node: Some("worker-1".into()),
            }
        );
    }

    /// Scenario: A token without a node claim cannot act for ambient pods
    #[test]
    fn a_token_without_a_node_claim_cannot_act_for_ambient_pods() {
        let sa = "system:serviceaccount:plexus-system:plexus-node";
        for nodes in [None, Some(vec![]), Some(vec![""]), Some(vec!["a", "b"])] {
            let w = reviewed_workload(user(sa, nodes.clone())).unwrap();
            assert_eq!(w.node, None, "{nodes:?}");
            assert_eq!(w.service_account, "plexus-node");
        }
        assert!(reviewed_workload(user("system:node:worker-1", Some(vec!["worker-1"]))).is_err());
        assert!(reviewed_workload(user("system:serviceaccount::x", None)).is_err());
    }
}
