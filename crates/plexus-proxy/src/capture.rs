//! Capture on a node running the plexus CNI (IPv4): an nftables table that
//! sends the TCP connections from and to the node's ambient pods to the node
//! proxy with TPROXY, and a policy route that delivers them locally.

use std::io::Write;
use std::net::IpAddr;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

use crate::node::Capture;

/// The nftables table the node proxy owns.
pub const TABLE: &str = "plexus_mesh";
/// The mark bit of packets delivered to the node proxy, clear of kube-proxy's
/// (0x4000, 0x8000) and plexus's (0x00400000).
pub const MARK: u32 = 0x0010_0000;
/// The routing table and rule preference of the local route.
pub const ROUTE_TABLE: u32 = 15006;

#[derive(Debug, Clone)]
pub struct NodeCapture {
    pub outbound_port: u16,
    pub inbound_port: u16,
}

impl Default for NodeCapture {
    fn default() -> Self {
        Self {
            outbound_port: 15001,
            inbound_port: 15006,
        }
    }
}

impl NodeCapture {
    /// `nft -f` input that replaces the table in one transaction: packets
    /// claiming an ambient pod's address from anywhere but its interface are
    /// dropped first, packets of the node proxy's connected sockets go to it,
    /// TCP connections and UDP packets to its listener ports on the node's
    /// addresses are dropped, the node's own addresses are left alone, then
    /// TCP connections from and to ambient pods go to the outbound and
    /// inbound listeners. Nothing listens on UDP there; the drop keeps a
    /// later UDP listener closed to pods and the network.
    /// `socket wildcard 0` keeps the socket rule off the listeners, which
    /// are bound to `0.0.0.0` and would match any packet to their ports.
    /// When no node proxy listens, `tproxy` does not match and the next rule
    /// drops the packet.
    pub fn rules(&self, addresses: &[IpAddr]) -> String {
        let (out, inb) = (self.outbound_port, self.inbound_port);
        let mut elements: Vec<String> = addresses
            .iter()
            .filter(|a| a.is_ipv4())
            .map(ToString::to_string)
            .collect();
        elements.sort();
        elements.dedup();
        let elements = if elements.is_empty() {
            String::new()
        } else {
            format!("\t\telements = {{ {} }}\n", elements.join(", "))
        };
        let to_proxy = format!("meta mark set meta mark | {MARK:#010x}");
        format!(
            "table ip {TABLE}\n\
             delete table ip {TABLE}\n\
             table ip {TABLE} {{\n\
             \tset ambient {{\n\
             \t\ttype ipv4_addr\n\
             {elements}\
             \t}}\n\
             \tchain prerouting {{\n\
             \t\ttype filter hook prerouting priority dstnat + 10; policy accept;\n\
             \t\tip saddr @ambient fib saddr . iif oif missing counter drop comment \"spoofed ambient source\"\n\
             \t\tmeta l4proto tcp socket transparent 1 socket wildcard 0 {to_proxy} accept\n\
             \t\tmeta l4proto {{ tcp, udp }} fib daddr type local th dport {{ {out}, {inb} }} counter drop comment \"node proxy port\"\n\
             \t\tmeta l4proto tcp fib daddr type local accept\n\
             \t\tmeta l4proto tcp ip saddr @ambient tproxy to :{out} {to_proxy} accept\n\
             \t\tmeta l4proto tcp ip saddr @ambient counter drop comment \"no outbound listener\"\n\
             \t\tmeta l4proto tcp ip daddr @ambient tproxy to :{inb} {to_proxy} accept\n\
             \t\tmeta l4proto tcp ip daddr @ambient counter drop comment \"no inbound listener\"\n\
             \t}}\n\
             }}\n"
        )
    }

    /// Install the policy rule and the local route of marked packets. Both
    /// stay when the node proxy stops; repeating this changes nothing.
    pub fn install_route(&self) -> Result<()> {
        let table = ROUTE_TABLE.to_string();
        let mark = format!("{MARK:#x}/{MARK:#x}");
        // Remove copies left by earlier runs, then add one.
        for _ in 0..16 {
            let removed = Command::new("ip")
                .args(["-4", "rule", "del", "fwmark", &mark, "lookup", &table])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .context("run ip rule")?;
            if !removed.success() {
                break;
            }
        }
        ip(&[
            "-4", "rule", "add", "fwmark", &mark, "lookup", &table, "pref", &table,
        ])?;
        ip(&[
            "-4",
            "route",
            "replace",
            "local",
            "0.0.0.0/0",
            "dev",
            "lo",
            "table",
            &table,
        ])
    }
}

fn ip(args: &[&str]) -> Result<()> {
    let out = Command::new("ip").args(args).output().context("run ip")?;
    if !out.status.success() {
        bail!(
            "ip {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

impl Capture for NodeCapture {
    fn apply(&self, addresses: &[IpAddr]) -> Result<()> {
        let rules = self.rules(addresses);
        let mut child = Command::new("nft")
            .args(["-f", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .context("run nft")?;
        child
            .stdin
            .take()
            .context("nft stdin")?
            .write_all(rules.as_bytes())
            .context("write nft rules")?;
        let out = child.wait_with_output().context("wait for nft")?;
        if !out.status.success() {
            bail!("nft: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
        tracing::info!(addresses = addresses.len(), "capture installed");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Scenario: The capture table follows the workload list
    #[test]
    fn rules_capture_exactly_the_listed_addresses() {
        let c = NodeCapture::default();
        let rules = c.rules(&[
            "10.244.1.7".parse().unwrap(),
            "10.244.1.5".parse().unwrap(),
            "fd00::1".parse().unwrap(),
        ]);
        let lines: Vec<&str> = rules.lines().map(str::trim).collect();
        // One transaction that replaces the table.
        assert_eq!(
            &lines[..3],
            [
                "table ip plexus_mesh",
                "delete table ip plexus_mesh",
                "table ip plexus_mesh {"
            ]
        );
        assert!(
            lines.contains(&"elements = { 10.244.1.5, 10.244.1.7 }"),
            "{rules}"
        );
        let chain: Vec<&str> = lines
            .iter()
            .copied()
            .skip_while(|l| !l.starts_with("type filter hook prerouting"))
            .take_while(|l| *l != "}")
            .collect();
        assert_eq!(
            chain,
            [
                "type filter hook prerouting priority dstnat + 10; policy accept;",
                "ip saddr @ambient fib saddr . iif oif missing counter drop comment \"spoofed ambient source\"",
                "meta l4proto tcp socket transparent 1 socket wildcard 0 meta mark set meta mark | 0x00100000 accept",
                "meta l4proto { tcp, udp } fib daddr type local th dport { 15001, 15006 } counter drop comment \"node proxy port\"",
                "meta l4proto tcp fib daddr type local accept",
                "meta l4proto tcp ip saddr @ambient tproxy to :15001 meta mark set meta mark | 0x00100000 accept",
                "meta l4proto tcp ip saddr @ambient counter drop comment \"no outbound listener\"",
                "meta l4proto tcp ip daddr @ambient tproxy to :15006 meta mark set meta mark | 0x00100000 accept",
                "meta l4proto tcp ip daddr @ambient counter drop comment \"no inbound listener\"",
            ]
        );
        let empty = c.rules(&[]);
        assert!(!empty.contains("elements"), "an empty set captures nothing");
    }

    /// Scenario: The capture drops spoofed sources first
    #[test]
    fn the_capture_drops_spoofed_sources_first() {
        let rules = NodeCapture::default().rules(&["10.244.1.5".parse().unwrap()]);
        let chain: Vec<&str> = rules
            .lines()
            .map(str::trim)
            .skip_while(|l| !l.starts_with("type filter hook prerouting"))
            .skip(1)
            .take_while(|l| *l != "}")
            .collect();
        assert!(
            chain[0].contains("spoofed ambient source"),
            "no rule may accept a packet before the source check: {chain:?}"
        );
        let socket: Vec<&&str> = chain.iter().filter(|l| l.contains("socket")).collect();
        assert_eq!(socket.len(), 1, "{chain:?}");
        assert!(
            socket[0].contains("socket transparent 1 socket wildcard 0"),
            "the socket rule must not match the wildcard listeners: {}",
            socket[0]
        );
        // The listener ports on the node's addresses are dropped before the
        // node's addresses are accepted.
        let port = chain.iter().position(|l| l.contains("node proxy port"));
        let local = chain
            .iter()
            .position(|l| *l == "meta l4proto tcp fib daddr type local accept");
        assert!(port.is_some() && port < local, "{chain:?}");
    }

    /// Scenario: The capture drops UDP to the node proxy's ports
    #[test]
    fn the_capture_drops_udp_to_the_node_proxy_ports() {
        let rules = NodeCapture::default().rules(&["10.244.1.5".parse().unwrap()]);
        let chain: Vec<&str> = rules
            .lines()
            .map(str::trim)
            .skip_while(|l| !l.starts_with("type filter hook prerouting"))
            .skip(1)
            .take_while(|l| *l != "}")
            .collect();
        let port: Vec<usize> = (0..chain.len())
            .filter(|&i| chain[i].contains("node proxy port"))
            .collect();
        assert_eq!(port.len(), 1, "{chain:?}");
        let rule = chain[port[0]];
        assert!(
            rule.starts_with("meta l4proto { tcp, udp } fib daddr type local th dport { 15001, 15006 } counter drop"),
            "{rule}"
        );
        let accept = chain
            .iter()
            .position(|l| l.contains("fib daddr type local accept"));
        assert!(accept.is_some_and(|a| port[0] < a), "{chain:?}");
        // Only the spoofed-source drop and the TCP socket rule come first.
        assert!(chain[..port[0]].iter().all(|l| {
            l.contains("spoofed ambient source") || l.starts_with("meta l4proto tcp socket")
        }));
    }
}
