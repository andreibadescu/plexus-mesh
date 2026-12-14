//! Local mesh definition in a YAML file, reloaded when it changes.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use tokio::sync::watch;

use crate::model::Mesh;

pub fn load(path: &Path) -> Result<Mesh> {
    let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    parse(&text).with_context(|| format!("parse {}", path.display()))
}

pub fn parse(text: &str) -> Result<Mesh> {
    let mut mesh: Mesh = serde_yaml::from_str(text)?;
    mesh.normalize();
    Ok(mesh)
}

/// Poll `path` and publish every successfully parsed change. Parse errors
/// keep the previous model.
pub async fn watch_file(path: PathBuf, tx: watch::Sender<Arc<Mesh>>, interval: Duration) {
    let mut last = std::fs::read_to_string(&path).ok();
    loop {
        tokio::time::sleep(interval).await;
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        if last.as_deref() == Some(text.as_str()) {
            continue;
        }
        last = Some(text.clone());
        match parse(&text) {
            Ok(mesh) => {
                tracing::info!(path = %path.display(), "mesh file reloaded");
                tx.send_replace(Arc::new(mesh));
            }
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %format!("{e:#}"), "mesh file invalid; keeping previous")
            }
        }
    }
}
