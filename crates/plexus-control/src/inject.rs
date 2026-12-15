//! Sidecar injection: a mutating admission webhook that adds the iptables init
//! container and the proxy as a native sidecar.

use std::collections::BTreeSet;
use std::convert::Infallible;
use std::sync::Arc;

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use k8s_openapi::api::core::v1::{
    Capabilities, Container, ContainerPort, EnvVar, EnvVarSource, HTTPGetAction,
    ObjectFieldSelector, Pod, Probe, ProjectedVolumeSource, SecurityContext,
    ServiceAccountTokenProjection, Volume, VolumeMount, VolumeProjection,
};
use k8s_openapi::apimachinery::pkg::util::intstr::IntOrString;
use kube::core::DynamicObject;
use kube::core::admission::{AdmissionRequest, AdmissionResponse, AdmissionReview};
use tokio::net::TcpListener;

use crate::auth::AUDIENCE;
use crate::kube_source::PROXY_CONTAINER;

pub const INIT_CONTAINER: &str = "plexus-init";
pub const INJECT_ANNOTATION: &str = "plexus.dev/inject";
pub const EXCLUDE_ANNOTATION: &str = "plexus.dev/exclude-inbound-ports";
pub const STATUS_ANNOTATION: &str = "plexus.dev/status";
pub const PROXY_UID: i64 = 1337;
const TOKEN_VOLUME: &str = "plexus-token";
const TOKEN_DIR: &str = "/var/run/secrets/plexus";
const HEALTH_PORT: i32 = 15021;
/// Largest AdmissionReview body accepted (the API server's request limit is 3 MiB).
const MAX_REVIEW_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct InjectConfig {
    pub proxy_image: String,
    pub image_pull_policy: String,
    pub control_plane_url: String,
    pub control_plane_name: String,
    pub ca_root_pem: String,
    pub trust_domain: String,
}

fn env(name: &str, value: &str) -> EnvVar {
    EnvVar {
        name: name.into(),
        value: Some(value.into()),
        value_from: None,
    }
}

fn field_env(name: &str, path: &str) -> EnvVar {
    EnvVar {
        name: name.into(),
        value: None,
        value_from: Some(EnvVarSource {
            field_ref: Some(ObjectFieldSelector {
                field_path: path.into(),
                api_version: None,
            }),
            ..Default::default()
        }),
    }
}

/// Path on the proxy health port that runs one application probe.
pub fn app_health_path(container: &str, kind: &str) -> String {
    format!("/app-health/{container}/{kind}")
}

/// Point kubelet `httpGet` and `tcpSocket` probes at the proxy health port, so
/// they keep working in STRICT mode without opening the application port.
/// Returns the probes for the proxy (`PLEXUS_APP_PROBES`) and the ports of
/// probes that cannot be rewritten (gRPC, HTTPS), which bypass capture instead.
fn rewrite_probes(pod: &mut Pod) -> (serde_json::Map<String, serde_json::Value>, BTreeSet<u16>) {
    let mut probes = serde_json::Map::new();
    let mut excluded = BTreeSet::new();
    let Some(spec) = pod.spec.as_mut() else {
        return (probes, excluded);
    };
    for c in &mut spec.containers {
        let named: Vec<(String, i32)> = c
            .ports
            .iter()
            .flatten()
            .filter_map(|p| Some((p.name.clone()?, p.container_port)))
            .collect();
        let resolve = |p: &IntOrString| match p {
            IntOrString::Int(n) => u16::try_from(*n).ok(),
            IntOrString::String(name) => named
                .iter()
                .find(|(n, _)| n == name)
                .and_then(|(_, port)| u16::try_from(*port).ok()),
        };
        let name = c.name.clone();
        for (kind, probe) in [
            ("liveness", &mut c.liveness_probe),
            ("readiness", &mut c.readiness_probe),
            ("startup", &mut c.startup_probe),
        ] {
            let Some(probe) = probe.as_mut() else {
                continue;
            };
            let target = if let Some(h) = &probe.http_get {
                let https = h
                    .scheme
                    .as_deref()
                    .is_some_and(|s| s.eq_ignore_ascii_case("HTTPS"));
                match resolve(&h.port) {
                    Some(port) if https => {
                        excluded.insert(port);
                        None
                    }
                    Some(port) => {
                        let path = h.path.clone().unwrap_or_else(|| "/".into());
                        let mut target = serde_json::json!({ "port": port, "path": path });
                        if let Some(host) = &h.host {
                            target["host"] = host.clone().into();
                        }
                        let headers: Vec<serde_json::Value> = h
                            .http_headers
                            .iter()
                            .flatten()
                            .map(|hh| serde_json::json!({ "name": hh.name, "value": hh.value }))
                            .collect();
                        if !headers.is_empty() {
                            target["headers"] = headers.into();
                        }
                        Some(target)
                    }
                    None => None,
                }
            } else if let Some(t) = &probe.tcp_socket {
                resolve(&t.port).map(|port| serde_json::json!({ "port": port, "tcp": true }))
            } else {
                if let Some(port) = probe.grpc.as_ref().and_then(|g| u16::try_from(g.port).ok()) {
                    excluded.insert(port);
                }
                None
            };
            if let Some(target) = target {
                let path = app_health_path(&name, kind);
                probes.insert(path.clone(), target);
                probe.tcp_socket = None;
                probe.http_get = Some(HTTPGetAction {
                    path: Some(path),
                    port: IntOrString::Int(HEALTH_PORT),
                    ..Default::default()
                });
            }
        }
    }
    (probes, excluded)
}

fn annotation<'a>(pod: &'a Pod, name: &str) -> Option<&'a str> {
    pod.metadata
        .annotations
        .as_ref()
        .and_then(|a| a.get(name))
        .map(String::as_str)
}

pub fn host_network(pod: &Pod) -> bool {
    pod.spec
        .as_ref()
        .and_then(|s| s.host_network)
        .unwrap_or(false)
}

fn needs_injection(pod: &Pod) -> bool {
    annotation(pod, INJECT_ANNOTATION) != Some("false")
        && !host_network(pod)
        && !crate::kube_source::has_sidecar(pod)
}

/// Settings every proxy reads from its environment.
fn proxy_env(cfg: &InjectConfig) -> Vec<EnvVar> {
    vec![
        env("PLEXUS_CONTROL_PLANE", &cfg.control_plane_url),
        env("PLEXUS_CONTROL_PLANE_NAME", &cfg.control_plane_name),
        env("PLEXUS_CA_ROOT_PEM", &cfg.ca_root_pem),
        env("PLEXUS_TOKEN_FILE", &format!("{TOKEN_DIR}/token")),
        env("PLEXUS_TRUST_DOMAIN", &cfg.trust_domain),
        field_env("POD_NAME", "metadata.name"),
        field_env("POD_NAMESPACE", "metadata.namespace"),
        field_env("POD_IP", "status.podIP"),
    ]
}

fn token_mount() -> VolumeMount {
    VolumeMount {
        name: TOKEN_VOLUME.into(),
        mount_path: TOKEN_DIR.into(),
        read_only: Some(true),
        ..Default::default()
    }
}

/// The service account token for the control plane's audience.
fn token_volume() -> Volume {
    Volume {
        name: TOKEN_VOLUME.into(),
        projected: Some(ProjectedVolumeSource {
            sources: Some(vec![VolumeProjection {
                service_account_token: Some(ServiceAccountTokenProjection {
                    audience: Some(AUDIENCE.into()),
                    expiration_seconds: Some(3600),
                    path: "token".into(),
                }),
                ..Default::default()
            }]),
            default_mode: None,
        }),
        ..Default::default()
    }
}

/// A gateway pod runs the proxy as its own `plexus-proxy` container. It gets the
/// proxy settings and token, and no capture or sidecar. Image `auto` becomes the
/// proxy image.
fn inject_gateway(pod: &Pod, cfg: &InjectConfig) -> Option<Pod> {
    if annotation(pod, STATUS_ANNOTATION) == Some("injected") || host_network(pod) {
        return None;
    }
    let mut out = pod.clone();
    let spec = out.spec.as_mut()?;
    let proxy = spec
        .containers
        .iter_mut()
        .find(|c| c.name == PROXY_CONTAINER)?;
    if proxy.image.as_deref().is_none_or(|i| i == "auto") {
        proxy.image = Some(cfg.proxy_image.clone());
        proxy.image_pull_policy = Some(cfg.image_pull_policy.clone());
    }
    let wanted = proxy_env(cfg);
    let env = proxy.env.get_or_insert_with(Vec::new);
    env.retain(|e| !wanted.iter().any(|w| w.name == e.name));
    env.extend(wanted);
    proxy
        .volume_mounts
        .get_or_insert_with(Vec::new)
        .push(token_mount());
    spec.volumes
        .get_or_insert_with(Vec::new)
        .push(token_volume());
    out.metadata
        .annotations
        .get_or_insert_with(Default::default)
        .insert(STATUS_ANNOTATION.into(), "injected".into());
    Some(out)
}

/// Return the mutated pod, or `None` when the pod must be left alone.
pub fn inject(pod: &Pod, cfg: &InjectConfig) -> Option<Pod> {
    if annotation(pod, INJECT_ANNOTATION) == Some(crate::kube_source::GATEWAY_INJECTION) {
        return inject_gateway(pod, cfg);
    }
    if !needs_injection(pod) {
        return None;
    }
    let mut out = pod.clone();
    let (app_probes, mut excluded) = rewrite_probes(&mut out);
    if let Some(list) = pod
        .metadata
        .annotations
        .as_ref()
        .and_then(|a| a.get(EXCLUDE_ANNOTATION))
    {
        excluded.extend(list.split(',').filter_map(|p| p.trim().parse::<u16>().ok()));
    }
    let excluded = excluded
        .iter()
        .map(u16::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let pull = Some(cfg.image_pull_policy.clone());

    let mut init_args = vec!["init-iptables".to_string()];
    if !excluded.is_empty() {
        init_args.push(format!("--exclude-inbound-ports={excluded}"));
    }
    let init = Container {
        name: INIT_CONTAINER.into(),
        image: Some(cfg.proxy_image.clone()),
        image_pull_policy: pull.clone(),
        args: Some(init_args),
        security_context: Some(SecurityContext {
            run_as_user: Some(0),
            run_as_non_root: Some(false),
            allow_privilege_escalation: Some(false),
            read_only_root_filesystem: Some(true),
            capabilities: Some(Capabilities {
                add: Some(vec!["NET_ADMIN".into(), "NET_RAW".into()]),
                drop: Some(vec!["ALL".into()]),
            }),
            ..Default::default()
        }),
        ..Default::default()
    };
    let health = Probe {
        http_get: Some(HTTPGetAction {
            path: Some("/healthz/ready".into()),
            port: IntOrString::Int(HEALTH_PORT),
            ..Default::default()
        }),
        period_seconds: Some(1),
        failure_threshold: Some(120),
        ..Default::default()
    };
    let proxy = Container {
        name: PROXY_CONTAINER.into(),
        image: Some(cfg.proxy_image.clone()),
        image_pull_policy: pull,
        args: Some(vec!["run".into()]),
        // Native sidecar: started before, and stopped after, the app containers.
        restart_policy: Some("Always".into()),
        env: Some(
            proxy_env(cfg)
                .into_iter()
                .chain([env(
                    "PLEXUS_APP_PROBES",
                    &serde_json::Value::Object(app_probes).to_string(),
                )])
                .collect(),
        ),
        ports: Some(vec![ContainerPort {
            name: Some("plexus-health".into()),
            container_port: HEALTH_PORT,
            ..Default::default()
        }]),
        startup_probe: Some(health.clone()),
        readiness_probe: Some(Probe {
            failure_threshold: Some(3),
            ..health
        }),
        security_context: Some(SecurityContext {
            run_as_user: Some(PROXY_UID),
            run_as_group: Some(PROXY_UID),
            run_as_non_root: Some(true),
            allow_privilege_escalation: Some(false),
            read_only_root_filesystem: Some(true),
            capabilities: Some(Capabilities {
                add: None,
                drop: Some(vec!["ALL".into()]),
            }),
            ..Default::default()
        }),
        volume_mounts: Some(vec![token_mount()]),
        ..Default::default()
    };
    let spec = out.spec.get_or_insert_with(Default::default);
    let mut inits = vec![init, proxy];
    inits.extend(spec.init_containers.take().unwrap_or_default());
    spec.init_containers = Some(inits);
    spec.volumes
        .get_or_insert_with(Vec::new)
        .push(token_volume());
    out.metadata
        .annotations
        .get_or_insert_with(Default::default)
        .insert(STATUS_ANNOTATION.into(), "injected".into());
    Some(out)
}

/// The init container of ambient pods: it waits until the node proxy serves
/// the pod, so the pod's containers never run uncaptured.
pub const AMBIENT_WAIT_CONTAINER: &str = "plexus-ambient-wait";
/// The wait container's only argument, the `plexus-proxy` subcommand.
pub const AMBIENT_WAIT_ARG: &str = "ambient-wait";

/// An image reference without its digest and tag: `host:5000/plexus-proxy`
/// for `host:5000/plexus-proxy:0.1@sha256:...`.
fn image_repository(image: &str) -> &str {
    let name = image.split('@').next().unwrap_or(image);
    match name.rfind(':') {
        Some(i) if !name[i..].contains('/') => &name[..i],
        _ => name,
    }
}

/// A wait container that waits: named `plexus-ambient-wait`, an image of
/// `proxy_image`'s repository (any tag or digest, so running pods stay
/// ambient when the control plane moves to a new proxy image), the image's
/// own command, exactly the argument `ambient-wait` (`ambient-wait --help`
/// exits at once) and not restartable (a restartable init container counts
/// as started as soon as it runs, so the next containers would not wait).
pub fn is_ambient_wait(c: &Container, proxy_image: &str) -> bool {
    let repository = image_repository(proxy_image);
    c.name == AMBIENT_WAIT_CONTAINER
        && !repository.is_empty()
        && c.image
            .as_deref()
            .is_some_and(|i| image_repository(i) == repository)
        && c.command.as_ref().is_none_or(Vec::is_empty)
        && c.args.as_deref().is_some_and(|a| a == [AMBIENT_WAIT_ARG])
        && c.restart_policy.as_deref() != Some("Always")
}

/// Make a pod of an ambient namespace ambient: label it and add the wait
/// container first. `None` for pods opted out, on the host network, with a
/// sidecar or already handled.
pub fn inject_ambient(pod: &Pod, cfg: &InjectConfig) -> Option<Pod> {
    let waits = pod
        .spec
        .as_ref()
        .and_then(|s| s.init_containers.as_ref())
        .is_some_and(|c| c.iter().any(|c| c.name == AMBIENT_WAIT_CONTAINER));
    if annotation(pod, INJECT_ANNOTATION).is_some() || !needs_injection(pod) || waits {
        return None;
    }
    let mut out = pod.clone();
    out.metadata
        .labels
        .get_or_insert_with(Default::default)
        .insert(
            crate::kube_source::DATAPLANE_LABEL.into(),
            crate::kube_source::AMBIENT.into(),
        );
    let wait = Container {
        name: AMBIENT_WAIT_CONTAINER.into(),
        image: Some(cfg.proxy_image.clone()),
        image_pull_policy: Some(cfg.image_pull_policy.clone()),
        args: Some(vec![AMBIENT_WAIT_ARG.into()]),
        security_context: Some(SecurityContext {
            run_as_user: Some(PROXY_UID),
            run_as_group: Some(PROXY_UID),
            run_as_non_root: Some(true),
            allow_privilege_escalation: Some(false),
            read_only_root_filesystem: Some(true),
            capabilities: Some(Capabilities {
                add: None,
                drop: Some(vec!["ALL".into()]),
            }),
            ..Default::default()
        }),
        ..Default::default()
    };
    let spec = out.spec.get_or_insert_with(Default::default);
    let mut inits = vec![wait];
    inits.extend(spec.init_containers.take().unwrap_or_default());
    spec.init_containers = Some(inits);
    Some(out)
}

/// What a webhook path does to the pods it sees.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// `/inject`: sidecars and gateway proxies.
    Sidecar,
    /// `/inject-ambient`: pods of ambient namespaces.
    Ambient,
}

/// Handle one AdmissionReview body of the sidecar webhook.
pub fn review(body: &[u8], cfg: &InjectConfig) -> AdmissionReview<DynamicObject> {
    review_as(body, cfg, Mode::Sidecar)
}

/// Handle one AdmissionReview body and produce the response review.
pub fn review_as(body: &[u8], cfg: &InjectConfig, mode: Mode) -> AdmissionReview<DynamicObject> {
    let req: AdmissionRequest<Pod> = match serde_json::from_slice::<AdmissionReview<Pod>>(body)
        .map_err(|e| e.to_string())
        .and_then(|r| {
            r.try_into()
                .map_err(|e: kube::core::admission::ConvertAdmissionReviewError| e.to_string())
        }) {
        Ok(r) => r,
        Err(e) => return AdmissionResponse::invalid(e).into_review(),
    };
    let resp = AdmissionResponse::from(&req);
    let Some(pod) = &req.object else {
        return resp.into_review();
    };
    let mutated = match mode {
        Mode::Sidecar => inject(pod, cfg),
        Mode::Ambient => inject_ambient(pod, cfg),
    };
    let Some(mutated) = mutated else {
        return resp.into_review();
    };
    let patch = match (serde_json::to_value(pod), serde_json::to_value(&mutated)) {
        (Ok(before), Ok(after)) => json_patch::diff(&before, &after),
        _ => return resp.into_review(),
    };
    let what = if mode == Mode::Ambient {
        "ambient pod prepared"
    } else if annotation(pod, INJECT_ANNOTATION) == Some(crate::kube_source::GATEWAY_INJECTION) {
        "gateway proxy configured"
    } else {
        "sidecar injected"
    };
    tracing::info!(
        namespace = %req.namespace.as_deref().unwrap_or(""),
        pod = %pod.metadata.name.as_deref().or(pod.metadata.generate_name.as_deref()).unwrap_or(""),
        "{what}"
    );
    match resp.clone().with_patch(patch) {
        Ok(r) => r.into_review(),
        Err(e) => {
            tracing::warn!(error = %e, "could not serialize patch");
            resp.into_review()
        }
    }
}

/// Serve the webhook over TLS on `listener`.
pub async fn serve(listener: TcpListener, tls: Arc<rustls::ServerConfig>, cfg: Arc<InjectConfig>) {
    let acceptor = tokio_rustls::TlsAcceptor::from(tls);
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            continue;
        };
        let acceptor = acceptor.clone();
        let cfg = cfg.clone();
        tokio::spawn(async move {
            let Ok(tls) = acceptor.accept(stream).await else {
                return;
            };
            let svc = service_fn(move |req: hyper::Request<Incoming>| {
                let cfg = cfg.clone();
                async move {
                    let mode = match req.uri().path() {
                        "/inject" => Mode::Sidecar,
                        "/inject-ambient" => Mode::Ambient,
                        _ => {
                            let mut r =
                                hyper::Response::new(Full::new(Bytes::from_static(b"not found\n")));
                            *r.status_mut() = hyper::StatusCode::NOT_FOUND;
                            return Ok::<_, Infallible>(r);
                        }
                    };
                    let body = http_body_util::Limited::new(req.into_body(), MAX_REVIEW_BYTES)
                        .collect()
                        .await
                        .map(|b| b.to_bytes())
                        .unwrap_or_default();
                    let review = review_as(&body, &cfg, mode);
                    let json = serde_json::to_vec(&review).unwrap_or_default();
                    let mut r = hyper::Response::new(Full::new(Bytes::from(json)));
                    r.headers_mut().insert(
                        hyper::header::CONTENT_TYPE,
                        hyper::header::HeaderValue::from_static("application/json"),
                    );
                    Ok::<_, Infallible>(r)
                }
            });
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(tls), svc)
                .await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> InjectConfig {
        InjectConfig {
            proxy_image: "plexus-proxy:dev".into(),
            image_pull_policy: "IfNotPresent".into(),
            control_plane_url: "https://plexus-control.plexus-system.svc:15010".into(),
            control_plane_name: "plexus-control.plexus-system.svc".into(),
            ca_root_pem: "ROOT".into(),
            trust_domain: "cluster.local".into(),
        }
    }

    fn pod(annotations: &[(&str, &str)]) -> Pod {
        serde_json::from_value(serde_json::json!({
            "metadata": {
                "name": "web",
                "annotations": annotations.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<std::collections::BTreeMap<_, _>>(),
            },
            "spec": {
                "containers": [{
                    "name": "app",
                    "image": "app",
                    "ports": [{"name": "health", "containerPort": 8081}],
                    "readinessProbe": {"httpGet": {"path": "/ready", "port": "health"}},
                    "livenessProbe": {"tcpSocket": {"port": 8080}}
                }]
            }
        }))
        .unwrap()
    }

    #[test]
    fn injects_init_sidecar_token_and_rewrites_probes() {
        let out = inject(&pod(&[(EXCLUDE_ANNOTATION, "9090")]), &cfg()).unwrap();
        let spec = out.spec.unwrap();
        let inits = spec.init_containers.unwrap();
        assert_eq!(inits[0].name, INIT_CONTAINER);
        // Only the annotated port bypasses capture; probe ports stay protected.
        assert_eq!(
            inits[0].args.as_deref().unwrap(),
            ["init-iptables", "--exclude-inbound-ports=9090"]
        );
        let app = &spec.containers[0];
        let readiness = app
            .readiness_probe
            .as_ref()
            .unwrap()
            .http_get
            .as_ref()
            .unwrap();
        assert_eq!(readiness.port, IntOrString::Int(HEALTH_PORT));
        assert_eq!(readiness.path.as_deref(), Some("/app-health/app/readiness"));
        let liveness = app.liveness_probe.as_ref().unwrap();
        assert!(liveness.tcp_socket.is_none());
        let env = inits[1].env.as_ref().unwrap();
        let probes = env.iter().find(|e| e.name == "PLEXUS_APP_PROBES").unwrap();
        let probes: serde_json::Value =
            serde_json::from_str(probes.value.as_deref().unwrap()).unwrap();
        assert_eq!(
            probes["/app-health/app/readiness"],
            serde_json::json!({"port": 8081, "path": "/ready"})
        );
        assert_eq!(
            probes["/app-health/app/liveness"],
            serde_json::json!({"port": 8080, "tcp": true})
        );
        assert_eq!(inits[1].name, PROXY_CONTAINER);
        assert_eq!(inits[1].restart_policy.as_deref(), Some("Always"));
        assert_eq!(
            inits[1].security_context.as_ref().unwrap().run_as_user,
            Some(PROXY_UID)
        );
        let volume = &spec.volumes.unwrap()[0];
        let token = volume.projected.as_ref().unwrap().sources.as_ref().unwrap()[0]
            .service_account_token
            .as_ref()
            .unwrap();
        assert_eq!(token.audience.as_deref(), Some(AUDIENCE));
        assert_eq!(
            out.metadata.annotations.unwrap()[STATUS_ANNOTATION],
            "injected"
        );
    }

    #[test]
    fn probe_host_and_headers_are_kept() {
        let mut p = pod(&[]);
        let probe = p.spec.as_mut().unwrap().containers[0]
            .readiness_probe
            .as_mut()
            .unwrap();
        let get = probe.http_get.as_mut().unwrap();
        get.host = Some("app.internal".into());
        get.http_headers = Some(vec![k8s_openapi::api::core::v1::HTTPHeader {
            name: "x-probe".into(),
            value: "1".into(),
        }]);
        let out = inject(&p, &cfg()).unwrap();
        let spec = out.spec.unwrap();
        let env = spec.init_containers.unwrap()[1].env.clone().unwrap();
        let probes = env.iter().find(|e| e.name == "PLEXUS_APP_PROBES").unwrap();
        let probes: serde_json::Value =
            serde_json::from_str(probes.value.as_deref().unwrap()).unwrap();
        assert_eq!(
            probes["/app-health/app/readiness"],
            serde_json::json!({"port": 8081, "path": "/ready", "host": "app.internal", "headers": [{"name": "x-probe", "value": "1"}]})
        );
        // The proxy must be able to read what the injector writes.
        let parsed: std::collections::HashMap<String, plexus_proxy::admin::AppProbe> =
            serde_json::from_value(probes).unwrap();
        assert_eq!(
            parsed["/app-health/app/readiness"].host.as_deref(),
            Some("app.internal")
        );
    }

    /// Scenario: Gateway pods get proxy settings without capture
    #[test]
    fn gateway_pods_get_proxy_settings_without_capture() {
        let gateway: Pod = serde_json::from_value(serde_json::json!({
            "metadata": { "name": "ingress", "annotations": { INJECT_ANNOTATION: "gateway" } },
            "spec": { "containers": [{
                "name": PROXY_CONTAINER,
                "image": "auto",
                "args": ["run"],
                "env": [{ "name": "PLEXUS_CERT_DIR", "value": "/certs" },
                        { "name": "PLEXUS_CONTROL_PLANE", "value": "https://elsewhere:1" }],
                "volumeMounts": [{ "name": "certs", "mountPath": "/certs" }]
            }] }
        }))
        .unwrap();
        let out = inject(&gateway, &cfg()).unwrap();
        let spec = out.spec.as_ref().unwrap();
        assert!(spec.init_containers.is_none(), "no capture or sidecar");
        assert_eq!(spec.containers.len(), 1);
        let proxy = &spec.containers[0];
        assert_eq!(proxy.image.as_deref(), Some("plexus-proxy:dev"));
        assert_eq!(proxy.args.as_deref().unwrap(), ["run"]);
        let env = proxy.env.as_ref().unwrap();
        let value = |name: &str| {
            let found: Vec<_> = env.iter().filter(|e| e.name == name).collect();
            assert_eq!(found.len(), 1, "{name} once");
            found[0].clone()
        };
        assert_eq!(value("PLEXUS_CERT_DIR").value.as_deref(), Some("/certs"));
        assert_eq!(
            value("PLEXUS_CONTROL_PLANE").value.as_deref(),
            Some("https://plexus-control.plexus-system.svc:15010"),
            "the injector owns the control plane settings"
        );
        assert_eq!(value("PLEXUS_CA_ROOT_PEM").value.as_deref(), Some("ROOT"));
        assert_eq!(
            value("PLEXUS_TOKEN_FILE").value.as_deref(),
            Some("/var/run/secrets/plexus/token")
        );
        assert!(value("POD_NAME").value_from.is_some());
        assert!(env.iter().all(|e| e.name != "PLEXUS_APP_PROBES"));
        let mounts: Vec<&str> = proxy
            .volume_mounts
            .iter()
            .flatten()
            .map(|m| m.name.as_str())
            .collect();
        assert_eq!(mounts, ["certs", TOKEN_VOLUME]);
        let token = spec.volumes.as_ref().unwrap()[0]
            .projected
            .as_ref()
            .unwrap()
            .sources
            .as_ref()
            .unwrap()[0]
            .service_account_token
            .as_ref()
            .unwrap();
        assert_eq!(token.audience.as_deref(), Some(AUDIENCE));
        assert!(
            inject(&out, &cfg()).is_none(),
            "injecting again changes nothing"
        );

        let mut pinned = gateway.clone();
        pinned.spec.as_mut().unwrap().containers[0].image = Some("registry/proxy:1".into());
        let out = inject(&pinned, &cfg()).unwrap();
        assert_eq!(
            out.spec.unwrap().containers[0].image.as_deref(),
            Some("registry/proxy:1"),
            "an explicit image is kept"
        );
        let mut no_proxy = gateway;
        no_proxy.spec.as_mut().unwrap().containers[0].name = "app".into();
        assert!(inject(&no_proxy, &cfg()).is_none(), "nothing to configure");
    }

    #[test]
    fn opted_out_and_already_injected_pods_are_left_alone() {
        assert!(inject(&pod(&[(INJECT_ANNOTATION, "false")]), &cfg()).is_none());
        let once = inject(&pod(&[]), &cfg()).unwrap();
        assert!(inject(&once, &cfg()).is_none(), "injection is idempotent");
    }

    #[test]
    fn review_returns_json_patch() {
        let review_req = serde_json::json!({
            "apiVersion": "admission.k8s.io/v1",
            "kind": "AdmissionReview",
            "request": {
                "uid": "1",
                "kind": {"group": "", "version": "v1", "kind": "Pod"},
                "resource": {"group": "", "version": "v1", "resource": "pods"},
                "operation": "CREATE",
                "namespace": "demo",
                "userInfo": {},
                "object": serde_json::to_value(pod(&[])).unwrap(),
            }
        });
        let out = review(&serde_json::to_vec(&review_req).unwrap(), &cfg());
        let resp = out.response.unwrap();
        assert!(resp.allowed);
        let patch: serde_json::Value =
            serde_json::from_slice(resp.patch.as_ref().unwrap()).unwrap();
        assert!(patch.to_string().contains("plexus-proxy"));
    }

    /// Scenario: Pods of an ambient namespace become ambient workloads
    #[test]
    fn ambient_pods_get_the_label_and_the_wait_container() {
        let mut p = pod(&[]);
        p.spec.as_mut().unwrap().init_containers = Some(vec![Container {
            name: "migrate".into(),
            ..Default::default()
        }]);
        let out = inject_ambient(&p, &cfg()).unwrap();
        assert_eq!(
            out.metadata.labels.as_ref().unwrap()[crate::kube_source::DATAPLANE_LABEL],
            crate::kube_source::AMBIENT
        );
        let spec = out.spec.as_ref().unwrap();
        let inits = spec.init_containers.as_ref().unwrap();
        assert_eq!(
            inits.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
            [AMBIENT_WAIT_CONTAINER, "migrate"]
        );
        let wait = &inits[0];
        assert_eq!(wait.args.as_deref().unwrap(), ["ambient-wait"]);
        assert!(
            is_ambient_wait(wait, &cfg().proxy_image),
            "the control plane counts the wait container the webhook adds"
        );
        assert_eq!(wait.image.as_deref(), Some("plexus-proxy:dev"));
        let sc = wait.security_context.as_ref().unwrap();
        assert_eq!(sc.run_as_non_root, Some(true));
        assert_eq!(
            sc.capabilities.as_ref().unwrap().drop.as_deref(),
            Some(&["ALL".to_string()][..])
        );
        assert!(sc.capabilities.as_ref().unwrap().add.is_none());
        // No sidecar, probes untouched, no token.
        assert_eq!(spec.containers, p.spec.as_ref().unwrap().containers);
        assert!(spec.volumes.is_none());
        assert!(!crate::kube_source::has_sidecar(&out));
        assert!(inject_ambient(&out, &cfg()).is_none(), "already prepared");

        let review_req = serde_json::json!({
            "apiVersion": "admission.k8s.io/v1",
            "kind": "AdmissionReview",
            "request": {
                "uid": "1",
                "kind": {"group": "", "version": "v1", "kind": "Pod"},
                "resource": {"group": "", "version": "v1", "resource": "pods"},
                "operation": "CREATE",
                "namespace": "shop",
                "userInfo": {},
                "object": serde_json::to_value(pod(&[])).unwrap(),
            }
        });
        let out = review_as(
            &serde_json::to_vec(&review_req).unwrap(),
            &cfg(),
            Mode::Ambient,
        );
        let patch = String::from_utf8(out.response.unwrap().patch.unwrap()).unwrap();
        assert!(patch.contains(AMBIENT_WAIT_CONTAINER) && !patch.contains("plexus-init"));
    }

    /// Scenario: Pods with a sidecar or on the host network are not ambient
    #[test]
    fn opted_out_host_network_and_sidecar_pods_stay_out_of_ambient() {
        assert!(inject_ambient(&pod(&[(INJECT_ANNOTATION, "false")]), &cfg()).is_none());
        assert!(inject_ambient(&pod(&[(INJECT_ANNOTATION, "gateway")]), &cfg()).is_none());
        let mut host = pod(&[]);
        host.spec.as_mut().unwrap().host_network = Some(true);
        assert!(inject_ambient(&host, &cfg()).is_none());
        let sidecar = inject(&pod(&[]), &cfg()).unwrap();
        assert!(inject_ambient(&sidecar, &cfg()).is_none());
    }

    #[test]
    fn image_repositories_drop_the_tag_and_digest() {
        for (image, repository) in [
            ("plexus-proxy", "plexus-proxy"),
            ("plexus-proxy:dev", "plexus-proxy"),
            ("ghcr.io/a/plexus-proxy:0.1.0", "ghcr.io/a/plexus-proxy"),
            ("ghcr.io/a/plexus-proxy@sha256:ab", "ghcr.io/a/plexus-proxy"),
            (
                "ghcr.io/a/plexus-proxy:0.1@sha256:ab",
                "ghcr.io/a/plexus-proxy",
            ),
            ("host:5000/plexus-proxy", "host:5000/plexus-proxy"),
            ("host:5000/plexus-proxy:dev", "host:5000/plexus-proxy"),
        ] {
            assert_eq!(image_repository(image), repository, "{image}");
        }
    }
}
