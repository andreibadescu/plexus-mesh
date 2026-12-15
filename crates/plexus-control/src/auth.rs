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
        let username = status.user.and_then(|u| u.username).unwrap_or_default();
        match username
            .strip_prefix("system:serviceaccount:")
            .and_then(|r| r.split_once(':'))
        {
            Some((ns, sa)) if !ns.is_empty() && !sa.is_empty() => Ok(Workload {
                namespace: ns.to_owned(),
                service_account: sa.to_owned(),
                node: None,
            }),
            _ => Err(Status::permission_denied(
                "token does not belong to a service account",
            )),
        }
    }
}
