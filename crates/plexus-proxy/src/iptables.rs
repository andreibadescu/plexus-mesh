//! Transparent capture rules for the pod network namespace (IPv4, nat table).

use std::io::Write;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

#[derive(Debug, Clone)]
pub struct CaptureOpts {
    pub proxy_uid: u32,
    pub inbound_port: u16,
    pub outbound_port: u16,
    /// Inbound ports that bypass the proxy, such as kubelet probe ports.
    pub exclude_inbound: Vec<u16>,
}

/// Ports reserved for the proxy itself (admin, capture and health).
pub const PROXY_PORTS: &str = "15000:15021";

/// `iptables-restore --noflush` input that installs the capture chains.
pub fn rules(o: &CaptureOpts) -> String {
    let mut r = String::from("*nat\n");
    for chain in [
        "PLEXUS_INBOUND",
        "PLEXUS_IN_REDIRECT",
        "PLEXUS_OUTPUT",
        "PLEXUS_REDIRECT",
    ] {
        r.push_str(&format!(":{chain} - [0:0]\n"));
    }
    r.push_str(&format!(
        "-A PLEXUS_IN_REDIRECT -p tcp -j REDIRECT --to-ports {}\n",
        o.inbound_port
    ));
    r.push_str(&format!(
        "-A PLEXUS_REDIRECT -p tcp -j REDIRECT --to-ports {}\n",
        o.outbound_port
    ));
    r.push_str("-A PREROUTING -p tcp -j PLEXUS_INBOUND\n");
    r.push_str(&format!(
        "-A PLEXUS_INBOUND -p tcp --dport {PROXY_PORTS} -j RETURN\n"
    ));
    let mut excluded = o.exclude_inbound.clone();
    excluded.sort_unstable();
    excluded.dedup();
    for p in excluded {
        r.push_str(&format!("-A PLEXUS_INBOUND -p tcp --dport {p} -j RETURN\n"));
    }
    r.push_str("-A PLEXUS_INBOUND -p tcp -j PLEXUS_IN_REDIRECT\n");
    r.push_str("-A OUTPUT -p tcp -j PLEXUS_OUTPUT\n");
    r.push_str(&format!(
        "-A PLEXUS_OUTPUT -m owner --uid-owner {} -j RETURN\n",
        o.proxy_uid
    ));
    r.push_str("-A PLEXUS_OUTPUT -d 127.0.0.1/32 -j RETURN\n");
    r.push_str("-A PLEXUS_OUTPUT -j PLEXUS_REDIRECT\n");
    r.push_str("COMMIT\n");
    r
}

/// Install the rules with `iptables-restore`.
pub fn apply(o: &CaptureOpts) -> Result<()> {
    let rules = rules(o);
    let mut child = Command::new("iptables-restore")
        .arg("--noflush")
        .stdin(Stdio::piped())
        .spawn()
        .context("run iptables-restore")?;
    child
        .stdin
        .take()
        .context("iptables-restore stdin")?
        .write_all(rules.as_bytes())?;
    let status = child.wait()?;
    if !status.success() {
        bail!("iptables-restore failed with {status}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_exclude_proxy_loopback_and_ports() {
        let r = rules(&CaptureOpts {
            proxy_uid: 1337,
            inbound_port: 15006,
            outbound_port: 15001,
            exclude_inbound: vec![8081, 8081],
        });
        let expected = "\
*nat
:PLEXUS_INBOUND - [0:0]
:PLEXUS_IN_REDIRECT - [0:0]
:PLEXUS_OUTPUT - [0:0]
:PLEXUS_REDIRECT - [0:0]
-A PLEXUS_IN_REDIRECT -p tcp -j REDIRECT --to-ports 15006
-A PLEXUS_REDIRECT -p tcp -j REDIRECT --to-ports 15001
-A PREROUTING -p tcp -j PLEXUS_INBOUND
-A PLEXUS_INBOUND -p tcp --dport 15000:15021 -j RETURN
-A PLEXUS_INBOUND -p tcp --dport 8081 -j RETURN
-A PLEXUS_INBOUND -p tcp -j PLEXUS_IN_REDIRECT
-A OUTPUT -p tcp -j PLEXUS_OUTPUT
-A PLEXUS_OUTPUT -m owner --uid-owner 1337 -j RETURN
-A PLEXUS_OUTPUT -d 127.0.0.1/32 -j RETURN
-A PLEXUS_OUTPUT -j PLEXUS_REDIRECT
COMMIT
";
        assert_eq!(r, expected);
    }
}
