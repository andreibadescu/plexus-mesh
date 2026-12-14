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

/// Jumps from built-in chains that already exist in the namespace.
#[derive(Debug, Clone, Copy, Default)]
pub struct ExistingJumps {
    pub prerouting: bool,
    pub output: bool,
}

/// `iptables-restore --noflush` input that installs the capture chains. Declaring
/// the PLEXUS chains flushes them, so only jumps from the built-in chains could
/// repeat; those already present are left out.
pub fn rules(o: &CaptureOpts, existing: ExistingJumps) -> String {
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
    if !existing.prerouting {
        r.push_str("-A PREROUTING -p tcp -j PLEXUS_INBOUND\n");
    }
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
    if !existing.output {
        r.push_str("-A OUTPUT -p tcp -j PLEXUS_OUTPUT\n");
    }
    r.push_str(&format!(
        "-A PLEXUS_OUTPUT -m owner --uid-owner {} -j RETURN\n",
        o.proxy_uid
    ));
    r.push_str("-A PLEXUS_OUTPUT -d 127.0.0.1/32 -j RETURN\n");
    r.push_str("-A PLEXUS_OUTPUT -j PLEXUS_REDIRECT\n");
    r.push_str("COMMIT\n");
    r
}

fn jump_exists(hook: &str, chain: &str) -> bool {
    Command::new("iptables")
        .args(["-t", "nat", "-C", hook, "-p", "tcp", "-j", chain])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Install the rules with `iptables-restore`. Safe to run more than once.
pub fn apply(o: &CaptureOpts) -> Result<()> {
    let existing = ExistingJumps {
        prerouting: jump_exists("PREROUTING", "PLEXUS_INBOUND"),
        output: jump_exists("OUTPUT", "PLEXUS_OUTPUT"),
    };
    let rules = rules(o, existing);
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

    fn opts() -> CaptureOpts {
        CaptureOpts {
            proxy_uid: 1337,
            inbound_port: 15006,
            outbound_port: 15001,
            exclude_inbound: vec![8081, 8081],
        }
    }

    #[test]
    fn existing_jumps_are_not_added_again() {
        let r = rules(
            &opts(),
            ExistingJumps {
                prerouting: true,
                output: true,
            },
        );
        assert!(!r.contains("-A PREROUTING"), "{r}");
        assert!(!r.contains("-A OUTPUT"), "{r}");
        assert!(
            r.contains(":PLEXUS_INBOUND - [0:0]"),
            "chains are still declared, which flushes them"
        );
        assert!(r.contains("-A PLEXUS_OUTPUT -j PLEXUS_REDIRECT"));
    }

    #[test]
    fn rules_exclude_proxy_loopback_and_ports() {
        let r = rules(&opts(), ExistingJumps::default());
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
