//! CA root persistence in a Kubernetes Secret.

use std::collections::BTreeMap;

use anyhow::{Context, Result};
use k8s_openapi::ByteString;
use k8s_openapi::api::core::v1::Secret;
use kube::api::{ObjectMeta, PostParams};
use kube::{Api, Client};
use plexus_identity::Ca;

pub const SECRET_NAME: &str = "plexus-ca";
const CERT_KEY: &str = "root.pem";
const KEY_KEY: &str = "root-key.pem";

fn from_secret(s: &Secret) -> Result<Ca> {
    let data = s.data.as_ref().context("CA secret has no data")?;
    let get = |k: &str| -> Result<String> {
        let v = data
            .get(k)
            .with_context(|| format!("CA secret has no {k}"))?;
        Ok(String::from_utf8(v.0.clone())?)
    };
    Ca::from_pem(&get(CERT_KEY)?, &get(KEY_KEY)?)
}

/// Load the root from `namespace/plexus-ca`, or create it. If another replica
/// creates it first, use theirs.
pub async fn load_or_create(client: Client, namespace: &str, trust_domain: &str) -> Result<Ca> {
    let api: Api<Secret> = Api::namespaced(client, namespace);
    if let Some(s) = api.get_opt(SECRET_NAME).await? {
        tracing::info!("loaded CA root from secret {namespace}/{SECRET_NAME}");
        return from_secret(&s);
    }
    let ca = Ca::generate(trust_domain)?;
    let secret = Secret {
        metadata: ObjectMeta {
            name: Some(SECRET_NAME.into()),
            namespace: Some(namespace.into()),
            ..Default::default()
        },
        type_: Some("Opaque".into()),
        data: Some(BTreeMap::from([
            (
                CERT_KEY.into(),
                ByteString(ca.root_pem().as_bytes().to_vec()),
            ),
            (
                KEY_KEY.into(),
                ByteString(ca.root_key_pem().as_bytes().to_vec()),
            ),
        ])),
        ..Default::default()
    };
    match api.create(&PostParams::default(), &secret).await {
        Ok(_) => {
            tracing::info!("created CA root in secret {namespace}/{SECRET_NAME}");
            Ok(ca)
        }
        Err(kube::Error::Api(e)) if e.code == 409 => from_secret(&api.get(SECRET_NAME).await?),
        Err(e) => Err(e.into()),
    }
}
