// SPDX-License-Identifier: GPL-3.0-or-later
//! Local namespace only. No connection attempts, command lines or environments.
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Read},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    time::{Duration, Instant},
};

const LIMIT: usize = 1024;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PortPolicy {
    pub block: bool,
    pub declared: Vec<u16>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    Tcp,
    Udp,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct Listener {
    pub protocol: Protocol,
    #[cfg_attr(feature = "utoipa", schema(value_type = String))]
    pub address: SocketAddr,
    pub container: Option<String>,
    pub pid: Option<u32>,
    #[serde(skip)]
    inode: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct Inventory {
    pub complete: bool,
    pub items: Vec<Listener>,
    #[serde(skip)]
    pub(super) engine: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct PortAudit {
    pub block: bool,
    pub complete: bool,
    pub port_exposed: Vec<Listener>,
}

impl PortAudit {
    pub fn clear(&self) -> bool {
        self.complete && self.port_exposed.is_empty()
    }
}

impl PortPolicy {
    pub(super) fn compare(&self, before: Inventory, after: Inventory) -> PortAudit {
        // A pre-existing SSH daemon is not an application change. Conversely
        // an expose declaration approves proxying, never a public host bind.
        let baseline: BTreeSet<_> = before
            .items
            .into_iter()
            .map(|mut item| {
                item.pid = None;
                item
            })
            .collect();
        let mut port_exposed = Vec::new();
        for mut item in after.items {
            let pid = item.pid.take();
            if (item.protocol == Protocol::Tcp && self.declared.contains(&item.address.port()))
                || (before.complete && !baseline.contains(&item))
            {
                item.pid = pid;
                port_exposed.push(item);
            }
        }
        PortAudit {
            block: self.block,
            complete: before.complete && after.complete,
            port_exposed,
        }
    }
}

// Linux renders each 32-bit address word in host byte order, including tcp6.
fn endpoint(raw: &str, v6: bool) -> Option<SocketAddr> {
    let (addr, port) = raw.split_once(':')?;
    if !addr.is_ascii() || addr.len() != if v6 { 32 } else { 8 } || port.len() != 4 {
        return None;
    }
    let word = |i| {
        u32::from_str_radix(&addr[i..i + 8], 16)
            .ok()
            .map(u32::to_ne_bytes)
    };
    let ip = if v6 {
        let mut bytes = [0; 16];
        for (index, dest) in bytes.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *dest = word(index * 8)?;
        }
        IpAddr::V6(Ipv6Addr::from(bytes)).to_canonical()
    } else {
        IpAddr::V4(Ipv4Addr::from(word(0)?))
    };
    Some(SocketAddr::new(ip, u16::from_str_radix(port, 16).ok()?))
}

fn parse(
    text: &str,
    protocol: Protocol,
    v6: bool,
    sockets: &mut BTreeMap<u64, Listener>,
) -> Option<()> {
    let mut lines = text.lines();
    if !lines.next()?.contains("local_address") {
        return None;
    }
    let listening = if protocol == Protocol::Tcp {
        "0A"
    } else {
        "07"
    };
    for line in lines {
        let mut cols = line.split_ascii_whitespace();
        let local = cols.nth(1)?;
        let remote = cols.next()?;
        let state = cols.next()?;
        if state != listening {
            continue;
        }
        let address = endpoint(local, v6)?;
        if address.ip().is_loopback() || address.port() == 0 || endpoint(remote, v6)?.port() != 0 {
            continue;
        }
        let inode = cols.nth(5)?.parse::<u64>().ok()?;
        if inode == 0 || sockets.len() >= LIMIT {
            return None;
        }
        if sockets
            .insert(
                inode,
                Listener {
                    protocol,
                    address,
                    container: None,
                    pid: None,
                    inode: Some(inode),
                },
            )
            .is_some()
        {
            return None;
        }
    }
    Some(())
}

// Ownership is best-effort: non-root SSH accounts cannot read other users'
// descriptors. Missing ownership never removes a listener from the report.
fn owners(sockets: &mut BTreeMap<u64, Listener>) -> io::Result<()> {
    let deadline = Instant::now() + Duration::from_millis(100);
    let mut remaining = 16384;
    for entry in fs::read_dir("/proc")?.flatten().take(4096) {
        if Instant::now() >= deadline || sockets.is_empty() {
            break;
        }
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        let Ok(fds) = fs::read_dir(entry.path().join("fd")) else {
            continue;
        };
        for fd in fds.flatten() {
            if remaining == 0 || Instant::now() >= deadline {
                return Ok(());
            }
            remaining -= 1;
            let Ok(link) = fs::read_link(fd.path()) else {
                continue;
            };
            if let Some(item) = link
                .to_str()
                .and_then(|s| s.strip_prefix("socket:["))
                .and_then(|s| s.strip_suffix(']'))
                .and_then(|s| s.parse::<u64>().ok())
                .and_then(|inode| sockets.get_mut(&inode))
            {
                item.pid.get_or_insert(pid);
            }
        }
    }
    Ok(())
}

fn host() -> Inventory {
    let mut sockets = BTreeMap::new();
    let mut complete = true;
    for (name, protocol) in [
        ("tcp", Protocol::Tcp),
        ("tcp6", Protocol::Tcp),
        ("udp", Protocol::Udp),
        ("udp6", Protocol::Udp),
    ] {
        let v6 = name.ends_with('6');
        let mut text = String::new();
        let read = fs::File::open(format!("/proc/net/{name}"));
        if v6
            && read
                .as_ref()
                .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
            && !std::path::Path::new("/proc/net/if_inet6").exists()
        {
            continue;
        }
        const MAX: u64 = 4 << 20;
        if !read
            .and_then(|file| file.take(MAX + 1).read_to_string(&mut text))
            .is_ok_and(|n| n as u64 <= MAX)
            || parse(&text, protocol, v6, &mut sockets).is_none()
        {
            complete = false;
        }
    }
    let _ = owners(&mut sockets);
    Inventory {
        complete,
        items: sockets.into_values().collect(),
        engine: false,
    }
}

fn published(inventory: &mut Inventory, containers: &serde_json::Value) -> Option<()> {
    for container in containers.as_array()? {
        let id = container["Id"].as_str()?;
        if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        if container
            .get("Ports")
            .is_some_and(serde_json::Value::is_null)
        {
            continue;
        }
        for port in container["Ports"].as_array()? {
            let Some(public) = port.get("PublicPort") else {
                continue;
            };
            let public = u16::try_from(public.as_u64()?).ok()?;
            let ip = port["IP"].as_str()?.parse::<IpAddr>().ok()?.to_canonical();
            if ip.is_loopback() {
                continue;
            }
            let protocol = match port["Type"].as_str()? {
                "tcp" => Protocol::Tcp,
                "udp" => Protocol::Udp,
                _ => return None,
            };
            if inventory.items.len() >= LIMIT || public == 0 {
                return None;
            }
            let address = SocketAddr::new(ip, public);
            let container = (!super::engine::sandbox(&container["Labels"])).then(|| id.to_owned());
            if let Some(existing) = inventory
                .items
                .iter_mut()
                .find(|l| l.address == address && l.protocol == protocol && l.container.is_none())
            {
                existing.container = container;
            } else {
                inventory.items.push(Listener {
                    protocol,
                    address,
                    container,
                    pid: None,
                    inode: None,
                });
            }
        }
    }
    Some(())
}

pub(super) async fn snapshot(require_engine: bool) -> Inventory {
    let scan = async {
        let mut inventory = tokio::task::spawn_blocking(host).await.unwrap_or_default();
        match super::engine::published_ports(require_engine).await {
            Ok(Some(value)) => {
                inventory.engine = true;
                inventory.complete &= published(&mut inventory, &value).is_some();
            }
            Ok(None) => (),
            Err(_) => inventory.complete = false,
        }
        inventory.items.sort();
        inventory
    };
    tokio::time::timeout(Duration::from_secs(3), scan)
        .await
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    #[cfg(target_endian = "little")]
    fn linux_listeners_exclude_loopback_mapped_and_connected_sockets() {
        let mut sockets = BTreeMap::new();
        let rows = "sl local_address rem_address st\n\
            0: 00000000:0016 00000000:0000 0A 0:0 0:0 0 0 0 100 1\n\
            1: 0200007F:1F90 00000000:0000 0A 0:0 0:0 0 0 0 101 1\n\
            2: 04030201:05DC 04030201:0016 01 0:0 0:0 0 0 0 102 1\n\
            3: 04030201:0035 00000000:0000 07 0:0 0:0 0 0 0 103 1\n";
        for protocol in [Protocol::Tcp, Protocol::Udp] {
            parse(rows, protocol, false, &mut sockets).unwrap();
        }
        let v6 = "sl local_address remote_address st\n\
            0: 00000000000000000000000001000000:1F90 00000000000000000000000000000000:0000 0A 0:0 0:0 0 0 0 104 1\n\
            1: 0000000000000000FFFF00000100007F:1F90 00000000000000000000000000000000:0000 0A 0:0 0:0 0 0 0 105 1\n\
            2: 00000000000000000000000000000000:1F90 00000000000000000000000000000000:0000 0A 0:0 0:0 0 0 0 106 1";
        parse(v6, Protocol::Tcp, true, &mut sockets).unwrap();
        assert_eq!(sockets.len(), 3);
        assert_eq!(sockets[&100].address.to_string(), "0.0.0.0:22");
        assert_eq!(sockets[&103].address.to_string(), "1.2.3.4:53");
        assert_eq!(sockets[&106].address.to_string(), "[::]:8080");
        assert!(parse(
            "local_address\n1: incomplete",
            Protocol::Tcp,
            false,
            &mut sockets
        )
        .is_none());
    }

    #[test]
    fn published_and_rebound_ports_are_findings_but_unrelated_services_are_not() {
        let socket = |port, inode| Listener {
            protocol: Protocol::Tcp,
            address: SocketAddr::from(([0; 4], port)),
            inode: Some(inode),
            pid: Some(17),
            container: None,
        };
        let before = Inventory {
            complete: true,
            items: vec![socket(22, 1), socket(8080, 2), socket(4000, 3)],
            engine: true,
        };
        let policy = PortPolicy {
            block: true,
            declared: vec![8080],
        };
        let mut after = before.clone();
        after.items[0].pid = None;
        after.items[2].inode = Some(4);
        let id = "a".repeat(64);
        published(
            &mut after,
            &json!([{"Id":id,"Ports":[
            {"IP":"::1","PublicPort":9090,"Type":"tcp"}, {"PrivatePort":80},
            {"IP":"0.0.0.0","PublicPort":4000,"Type":"tcp"},
            {"IP":"::","PublicPort":5000,"Type":"udp"}]}]),
        )
        .unwrap();
        let audit = policy.compare(before.clone(), after);
        assert!(audit.complete && !audit.clear());
        assert_eq!(
            audit
                .port_exposed
                .iter()
                .map(|item| item.address.port())
                .collect::<Vec<_>>(),
            [8080, 4000, 5000]
        );
        assert_eq!(audit.port_exposed[1].container, Some(id));
        let encoded = serde_json::to_string(&audit).unwrap();
        assert!(!encoded.contains("inode"));
        assert!(!policy.compare(before, Inventory::default()).clear());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn actual_loopback_is_not_in_host_inventory() {
        let local = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let inventory = host();
        assert!(inventory.complete);
        assert!(!inventory
            .items
            .iter()
            .any(|l| l.address == local.local_addr().unwrap()));
    }

    #[test]
    fn partial_or_invalid_inventory_never_grants_clearance() {
        let id = "f".repeat(64);
        let mut after = Inventory {
            complete: true,
            ..Default::default()
        };
        published(
            &mut after,
            &json!([{"Id":id,"Ports":null},
            {"Id":id,"Labels":{"io.jewel.sandbox":"true"},"Ports":[
                {"IP":"::ffff:127.0.0.1","PublicPort":8000,"Type":"tcp"},
                {"IP":"0.0.0.0","PublicPort":9000,"Type":"tcp"}]}]),
        )
        .unwrap();
        assert_eq!(after.items.len(), 1);
        assert_eq!(after.items[0].container, None);
        assert!(!serde_json::to_string(&after).unwrap().contains(&id));
        let policy = PortPolicy {
            block: true,
            declared: vec![],
        };
        let unknown = policy.compare(Inventory::default(), after.clone());
        assert!(!unknown.clear() && unknown.port_exposed.is_empty());
        for port in [
            json!({"PublicPort":9001,"Type":"tcp"}),
            json!({"IP":"::","PublicPort":65536,"Type":"udp"}),
        ] {
            assert!(published(&mut after, &json!([{"Id":id,"Ports":[port]}])).is_none());
        }
        let ports: Vec<_> = (1..=LIMIT)
            .map(|n| json!({"IP":"::","PublicPort":n,"Type":"udp"}))
            .collect();
        after.complete = published(&mut after, &json!([{"Id":id,"Ports":ports}])).is_some();
        assert_eq!(after.items.len(), LIMIT);
        assert!(!after.complete);
        let baseline = Inventory {
            complete: true,
            ..Default::default()
        };
        let partial = policy.compare(baseline, after);
        assert!(!partial.clear() && partial.port_exposed.len() == LIMIT);
    }
}
