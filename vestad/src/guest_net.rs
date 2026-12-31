//! What a guest agent may reach (see `guest_mode.rs`): the internet, DNS, and its own gateway's
//! port. The filter lives in the sidecar that owns the agent's network namespace, and the agent
//! holds no capability that could change it or send around it. Decisions only: Docker lives in
//! `docker.rs`.

use std::collections::BTreeSet;
use std::net::{Ipv4Addr, SocketAddrV4};

/// The Kubernetes project's `distroless-iptables` v0.8.7: nft plus a shell. The digest names the
/// multi-arch index, so one pin covers `x86_64` and arm64 and Docker checks what it pulls.
pub const FILTER_BASE_IMAGE: &str = "registry.k8s.io/build-image/distroless-iptables@sha256:cdac80d8683f9d8d3aa177383e3a5ab166df91d4e884199023d4a5b088f6015f";
const FILTER_TABLE: &str = "guest";
/// Marks a connection the filter allowed. Only a marked connection passes later, so one opened
/// before the rules were loaded does not outlive the load.
const ALLOWED_CONNECTION_MARK: u32 = 1;
const REFUSE: &str = "reject with icmpx type admin-prohibited";

/// Holds the host's own public addresses, which can change while the filter runs.
const HOST_SET: &str = "host";

/// Every IPv4 range that is not the public internet: the host's bridges, the LAN, a tailnet,
/// link-local, loopback, and the reserved, benchmark, and multicast ranges. The single address is
/// public, but one large cloud answers on it with the platform's services for the machine.
const PRIVATE_RANGES: &[(Ipv4Addr, u32)] = &[
    (Ipv4Addr::UNSPECIFIED, 8),
    (Ipv4Addr::new(10, 0, 0, 0), 8),
    (Ipv4Addr::new(100, 64, 0, 0), 10),
    (Ipv4Addr::new(127, 0, 0, 0), 8),
    (Ipv4Addr::new(169, 254, 0, 0), 16),
    (Ipv4Addr::new(168, 63, 129, 16), 32),
    (Ipv4Addr::new(172, 16, 0, 0), 12),
    (Ipv4Addr::new(192, 0, 0, 0), 24),
    (Ipv4Addr::new(192, 168, 0, 0), 16),
    (Ipv4Addr::new(198, 18, 0, 0), 15),
    (Ipv4Addr::new(224, 0, 0, 0), 3),
];

fn is_private(address: Ipv4Addr) -> bool {
    PRIVATE_RANGES
        .iter()
        .any(|(network, length)| (address.to_bits() ^ network.to_bits()) >> (32 - length) == 0)
}

/// The filter of one agent, in nft's own language. IPv6 has no accept rule outside loopback, so
/// it is refused whole. `agent_gateway` is the host's address on the agent's network: vestad calls
/// the agent from it, and nothing else may open a connection to the agent. A host address outside
/// the private ranges is refused through a set that `host_addresses_command` fills, since the host
/// answers on it without a hop.
pub fn filter_rules(vestad: SocketAddrV4, agent_gateway: Ipv4Addr) -> String {
    let refused = PRIVATE_RANGES
        .iter()
        .map(|(network, length)| format!("{network}/{length}"))
        .collect::<Vec<_>>()
        .join(", ");
    let allow = format!("ct mark set {ALLOWED_CONNECTION_MARK} accept");
    format!(
        "table inet {FILTER_TABLE} {{
  set {HOST_SET} {{
    type ipv4_addr;
  }}
  chain output {{
    type filter hook output priority filter; policy drop;
    oifname \"lo\" accept
    ct mark {ALLOWED_CONNECTION_MARK} accept
    ip daddr {} tcp dport {} {allow}
    ip daddr {{ {refused} }} {REFUSE}
    ip daddr @{HOST_SET} {REFUSE}
    meta nfproto ipv4 {allow}
    {REFUSE}
  }}
  chain input {{
    type filter hook input priority filter; policy drop;
    iifname \"lo\" accept
    ct mark {ALLOWED_CONNECTION_MARK} accept
    ip saddr {agent_gateway} meta l4proto tcp {allow}
  }}
}}
",
        vestad.ip(),
        vestad.port(),
    )
}

/// The public ones of the host's addresses, in one order whatever order the host lists them in.
pub fn public_addresses(host_addresses: impl IntoIterator<Item = Ipv4Addr>) -> BTreeSet<Ipv4Addr> {
    host_addresses.into_iter().filter(|address| !is_private(*address)).collect()
}

/// The command that makes `addresses` the ones a filter in force refuses. nft applies it whole or
/// not at all.
pub fn host_addresses_command(addresses: &BTreeSet<Ipv4Addr>) -> [String; 2] {
    let mut change = format!("flush set inet {FILTER_TABLE} {HOST_SET}");
    if !addresses.is_empty() {
        let list = addresses.iter().map(Ipv4Addr::to_string).collect::<Vec<_>>().join(", ");
        change = format!("{change}; add element inet {FILTER_TABLE} {HOST_SET} {{ {list} }}");
    }
    ["nft".to_string(), change]
}

/// The sidecar's command: load `rules`, then become `next`. A failed load ends the sidecar, and
/// Docker starts no container into the namespace of a stopped one.
pub fn filtered_command(rules: &str, next: &[String]) -> Vec<String> {
    let script = format!(
        "set -e\nnft -f - <<'RULES'\n{rules}RULES\nexec {}\n",
        next.join(" ")
    );
    vec!["sh".to_string(), "-c".to_string(), script]
}

/// Succeeds in a sidecar only once its filter is in force: nft loads a table whole or not at all.
pub const FILTER_PROBE: &[&str] = &["nft", "list", "table", "inet", FILTER_TABLE];

#[cfg(test)]
mod tests {
    use super::*;

    const VESTAD: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(172, 17, 0, 1), 7777);
    const AGENT_GATEWAY: Ipv4Addr = Ipv4Addr::new(172, 20, 0, 1);

    fn position(rules: &str, needle: &str) -> usize {
        rules.find(needle).unwrap_or_else(|| panic!("{needle} missing from:\n{rules}"))
    }

    #[test]
    fn only_the_gateway_port_is_allowed_ahead_of_the_refused_ranges() {
        let rules = filter_rules(VESTAD, AGENT_GATEWAY);
        let gateway = position(&rules, "ip daddr 172.17.0.1 tcp dport 7777 ct mark set 1 accept");
        let refused = position(&rules, "reject");
        let internet = position(&rules, "meta nfproto ipv4 ct mark set 1 accept");
        let host = position(&rules, "ip daddr @host reject");
        assert!(gateway < refused && refused < host && host < internet, "{rules}");
        assert_eq!(rules.matches("policy drop").count(), 2, "{rules}");
        assert!(!rules.contains("ipv6"), "nothing accepts IPv6: {rules}");
        for range in ["10.0.0.0/8", "100.64.0.0/10", "169.254.0.0/16", "168.63.129.16/32", "172.16.0.0/12", "192.168.0.0/16"] {
            assert!(rules.contains(range), "{range}: {rules}");
        }
    }

    #[test]
    fn only_the_public_addresses_of_the_host_fill_the_set() {
        let private = [
            Ipv4Addr::LOCALHOST,
            Ipv4Addr::new(172, 17, 0, 1),
            Ipv4Addr::new(192, 168, 0, 15),
            Ipv4Addr::new(100, 127, 255, 254),
            Ipv4Addr::new(168, 63, 129, 16),
        ];
        assert_eq!(host_addresses_command(&public_addresses(private)), ["nft", "flush set inet guest host"]);

        let public = [Ipv4Addr::new(203, 0, 113, 9), Ipv4Addr::new(100, 128, 0, 1), Ipv4Addr::new(168, 63, 129, 17)];
        let addresses = public_addresses(public.into_iter().chain(private).chain(public));
        assert_eq!(
            host_addresses_command(&addresses)[1],
            "flush set inet guest host; add element inet guest host { 100.128.0.1, 168.63.129.17, 203.0.113.9 }"
        );
    }

    #[test]
    fn only_the_agents_own_gateway_may_open_a_connection_to_it() {
        let rules = filter_rules(VESTAD, AGENT_GATEWAY);
        let input = &rules[position(&rules, "chain input")..];
        assert_eq!(input.matches("accept").count(), 3, "{input}");
        assert!(
            input.contains("ip saddr 172.20.0.1 meta l4proto tcp ct mark set 1 accept"),
            "{input}"
        );
    }

    #[test]
    fn the_command_loads_the_rules_before_it_becomes_the_next_program() {
        let command = filtered_command("table inet guest {}\n", &["sleep".into(), "infinity".into()]);
        assert_eq!(command[..2], ["sh", "-c"]);
        assert_eq!(
            command[2],
            "set -e\nnft -f - <<'RULES'\ntable inet guest {}\nRULES\nexec sleep infinity\n"
        );
    }
}
