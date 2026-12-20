// SPDX-License-Identifier: GPL-3.0-or-later
//! Per-host restrictions on the direct TCP peer.
use anyhow::{anyhow, ensure, Result};
use ipnet::IpNet;
use std::net::IpAddr;

const MAX_NETWORKS: usize = 64;

#[derive(Clone)]
pub struct AccessList {
    allow: Vec<IpNet>,
    deny: Vec<IpNet>,
}

impl AccessList {
    /// Each entry must name a network with an explicit prefix length.
    pub fn parse(allow: &[String], deny: &[String]) -> Result<Self> {
        ensure!(
            !allow.is_empty() || !deny.is_empty(),
            "proxy access list is empty"
        );
        ensure!(
            allow.len() <= MAX_NETWORKS && deny.len() <= MAX_NETWORKS,
            "proxy access list exceeds the per-list network limit"
        );
        let allow = networks(allow)?;
        let deny = networks(deny)?;
        ensure!(
            !allow.iter().any(|net| deny.contains(net)),
            "same proxy network in allow and deny lists"
        );
        Ok(Self { allow, deny })
    }

    /// Deny matches take precedence. An empty allow list admits all other peers.
    pub fn permits(&self, peer: IpAddr) -> bool {
        let peer = peer.to_canonical();
        !self.deny.iter().any(|net| net.contains(&peer))
            && (self.allow.is_empty() || self.allow.iter().any(|net| net.contains(&peer)))
    }
}

fn networks(entries: &[String]) -> Result<Vec<IpNet>> {
    let mut nets = Vec::with_capacity(entries.len());
    for entry in entries {
        let net = entry
            .parse::<IpNet>()
            .map_err(|_| anyhow!("invalid proxy access CIDR"))?;
        ensure!(
            entry
                .split_once('/')
                .is_some_and(|(_, prefix)| prefix == "0" || !prefix.starts_with('0')),
            "invalid proxy access prefix"
        );
        ensure!(
            net.addr() == net.network(),
            "proxy access CIDR has host bits set"
        );
        ensure!(
            net.addr() == net.addr().to_canonical(),
            "use IPv4 for mapped proxy access networks"
        );
        ensure!(!nets.contains(&net), "duplicate proxy access network");
        nets.push(net);
    }
    Ok(nets)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_explicit_networks_without_echoing_input() {
        for entry in [
            "",
            " ",
            "secret.example.com/32",
            "192.0.2.1",
            "2001:db8::",
            "192.0.2.1/24",
            "2001:db8::1/64",
            " 192.0.2.0/24",
            "192.0.2.0/24\n",
            "192.0.2.0/ 24",
            "192.0.2.0/33",
            "::/129",
            "::/",
            "::/+1",
            "::/00",
            "10.0.0.0/08",
            "::ffff:0:0/96",
            "::ffff:192.0.2.0/120",
            "::FFFF:c000:201/128",
        ] {
            let Err(error) = AccessList::parse(&[entry.into()], &[]) else {
                panic!("invalid proxy access CIDR accepted");
            };
            if !entry.trim().is_empty() {
                assert!(!format!("{error:#}").contains(entry));
            }
            assert!(AccessList::parse(&[], &[entry.into()]).is_err());
        }
    }

    #[test]
    fn rejects_empty_policies_and_equivalent_networks() {
        let a = "2001:DB8::/32".to_owned();
        let b = "2001:0db8:0:0:0:0:0:0/32".to_owned();
        assert!(AccessList::parse(&[], &[]).is_err());
        assert!(AccessList::parse(&[a.clone(), b.clone()], &[]).is_err());
        assert!(AccessList::parse(&[], &[a.clone(), b.clone()]).is_err());
        assert!(AccessList::parse(&[a], &[b]).is_err());
    }

    #[test]
    fn network_count_is_bounded_separately() {
        let allow: Vec<_> = (0..65).map(|i| format!("192.0.2.{i}/32")).collect();
        let deny: Vec<_> = (0..65).map(|i| format!("198.51.100.{i}/32")).collect();
        assert!(AccessList::parse(&allow[..64], &deny[..64]).is_ok());
        assert!(AccessList::parse(&allow, &[]).is_err());
        assert!(AccessList::parse(&[], &deny).is_err());
    }

    #[test]
    fn deny_wins_for_both_families_and_mapped_peers_use_ipv4() {
        let list = AccessList::parse(
            &["192.0.2.0/24".into(), "2001:db8::1/128".into()],
            &["192.0.2.1/32".into(), "2001:db8::/32".into()],
        )
        .unwrap();
        for peer in ["192.0.2.0", "192.0.2.255", "::ffff:192.0.2.2"] {
            assert!(list.permits(peer.parse().unwrap()));
        }
        for peer in [
            "192.0.2.1",
            "::ffff:192.0.2.1",
            "192.0.3.0",
            "2001:db8::1",
            "::1",
        ] {
            assert!(!list.permits(peer.parse().unwrap()));
        }
        let v6 = AccessList::parse(&["::/0".into()], &[]).unwrap();
        assert!(v6.permits("::1".parse().unwrap()));
        assert!(!v6.permits("::ffff:127.0.0.1".parse().unwrap()));
        let deny_only = AccessList::parse(&[], &["0.0.0.0/0".into()]).unwrap();
        assert!(!deny_only.permits("127.0.0.1".parse().unwrap()));
        assert!(deny_only.permits("2001:db8::1".parse().unwrap()));
    }
}
