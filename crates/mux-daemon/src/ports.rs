//! Listening TCP port detection for pane child processes.
//!
//! Runs off the main daemon lock on a background interval (and on-demand via
//! `spawn_blocking`):
//! - macOS: invokes `lsof -nP -iTCP -sTCP:LISTEN -F pcn`
//! - Linux: inspects `/proc/net/tcp`, `/proc/net/tcp6`, and `/proc/<pid>/fd`
//! - Degrades gracefully to an empty list whenever the tool or `/proc` is
//!   unavailable.

use std::collections::{HashMap, HashSet};
use std::net::{Ipv4Addr, Ipv6Addr};

use mux_protocol::ListeningPort;
use mux_workspace::PaneId;
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};

/// Maximum ancestor hops when attributing a listening PID to a pane shell PID.
const MAX_ANCESTOR_DEPTH: usize = 64;

#[derive(Clone, Debug, Eq, PartialEq)]
struct RawListeningSocket {
    port: u16,
    bind_addr: String,
    pid: u32,
    process_name: Option<String>,
}

/// Detect listening TCP ports currently owned by any live pane shell or its
/// descendant processes.
#[must_use]
pub fn detect_listening_ports(pane_shell_pids: &[(PaneId, u32)]) -> Vec<ListeningPort> {
    if pane_shell_pids.is_empty() {
        return Vec::new();
    }

    let pane_by_pid: HashMap<u32, PaneId> = pane_shell_pids
        .iter()
        .map(|&(pane_id, pid)| (pid, pane_id))
        .collect();
    let parent_by_pid = collect_process_parents();
    let raw_sockets = collect_platform_listening_sockets();

    attribute_sockets_to_panes(raw_sockets, &pane_by_pid, &parent_by_pid)
}

fn attribute_sockets_to_panes(
    raw_sockets: Vec<RawListeningSocket>,
    pane_by_pid: &HashMap<u32, PaneId>,
    parent_by_pid: &HashMap<u32, u32>,
) -> Vec<ListeningPort> {
    let mut seen = HashSet::new();
    let mut ports = Vec::new();

    for socket in raw_sockets {
        let Some(pane_id) = find_owning_pane(socket.pid, pane_by_pid, parent_by_pid) else {
            continue;
        };
        let key = (socket.port, socket.bind_addr.clone(), socket.pid, pane_id);
        if !seen.insert(key) {
            continue;
        }
        ports.push(ListeningPort {
            port: socket.port,
            bind_addr: socket.bind_addr,
            pid: Some(socket.pid),
            process_name: socket.process_name,
            pane_id: Some(pane_id),
        });
    }

    ports.sort_by(|left, right| {
        left.port
            .cmp(&right.port)
            .then_with(|| left.bind_addr.cmp(&right.bind_addr))
            .then_with(|| left.pid.cmp(&right.pid))
            .then_with(|| left.pane_id.cmp(&right.pane_id))
    });
    ports
}

fn find_owning_pane(
    pid: u32,
    pane_by_pid: &HashMap<u32, PaneId>,
    parent_by_pid: &HashMap<u32, u32>,
) -> Option<PaneId> {
    let mut current = pid;
    for _ in 0..MAX_ANCESTOR_DEPTH {
        if let Some(&pane_id) = pane_by_pid.get(&current) {
            return Some(pane_id);
        }
        let &parent = parent_by_pid.get(&current)?;
        if parent == 0 || parent == current {
            return None;
        }
        current = parent;
    }
    None
}

fn collect_process_parents() -> HashMap<u32, u32> {
    let mut system = System::new();
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
    let mut parents = HashMap::with_capacity(system.processes().len());
    for (pid, process) in system.processes() {
        if let Some(parent) = process.parent() {
            parents.insert(pid.as_u32(), parent.as_u32());
        }
    }
    parents
}

#[cfg(target_os = "macos")]
fn collect_platform_listening_sockets() -> Vec<RawListeningSocket> {
    use std::process::{Command, Stdio};

    let output = Command::new("lsof")
        .args(["-nP", "-iTCP", "-sTCP:LISTEN", "-F", "pcn"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    let Ok(output) = output else {
        return Vec::new();
    };
    if !output.status.success() && output.stdout.is_empty() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&output.stdout);
    parse_lsof_listen_output(&text)
}

#[cfg(target_os = "linux")]
fn collect_platform_listening_sockets() -> Vec<RawListeningSocket> {
    collect_linux_proc_listening_sockets()
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn collect_platform_listening_sockets() -> Vec<RawListeningSocket> {
    Vec::new()
}

/// Pure parser for `lsof -nP -iTCP -sTCP:LISTEN -F pcn` output.
#[allow(dead_code)]
fn parse_lsof_listen_output(output: &str) -> Vec<RawListeningSocket> {
    let mut sockets = Vec::new();
    let mut current_pid: Option<u32> = None;
    let mut current_name: Option<String> = None;

    for line in output.lines() {
        let Some(tag) = line.as_bytes().first().copied() else {
            continue;
        };
        let value = &line[1..];
        match tag {
            b'p' => {
                current_pid = value.trim().parse::<u32>().ok();
                current_name = None;
            }
            b'c' => {
                let trimmed = value.trim();
                if !trimmed.is_empty() {
                    current_name = Some(trimmed.to_owned());
                }
            }
            b'n' => {
                if let Some(pid) = current_pid
                    && let Some((bind_addr, port)) = parse_lsof_endpoint(value)
                {
                    sockets.push(RawListeningSocket {
                        port,
                        bind_addr,
                        pid,
                        process_name: current_name.clone(),
                    });
                }
            }
            _ => {}
        }
    }
    sockets
}

#[allow(dead_code)]
fn parse_lsof_endpoint(raw: &str) -> Option<(String, u16)> {
    // lsof may append " (LISTEN)" in some modes; strip trailing annotations.
    let endpoint = raw.split_whitespace().next()?;
    let (host, port_str) = endpoint.rsplit_once(':')?;
    let port = port_str.parse::<u16>().ok()?;
    if port == 0 {
        return None;
    }
    let bind_addr = match host {
        "*" => "0.0.0.0".to_owned(),
        other => other
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(other)
            .to_owned(),
    };
    Some((bind_addr, port))
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[allow(dead_code)]
struct ProcListenEntry {
    bind_addr: String,
    port: u16,
    inode: u64,
}

#[cfg(target_os = "linux")]
fn collect_linux_proc_listening_sockets() -> Vec<RawListeningSocket> {
    let mut entries = Vec::new();
    if let Ok(v4) = std::fs::read_to_string("/proc/net/tcp") {
        entries.extend(parse_proc_net_tcp(&v4, false));
    }
    if let Ok(v6) = std::fs::read_to_string("/proc/net/tcp6") {
        entries.extend(parse_proc_net_tcp(&v6, true));
    }
    if entries.is_empty() {
        return Vec::new();
    }

    let wanted_inodes: HashSet<u64> = entries.iter().map(|e| e.inode).collect();
    let inode_owners = map_linux_socket_inodes(&wanted_inodes);

    entries
        .into_iter()
        .filter_map(|entry| {
            let (pid, process_name) = inode_owners.get(&entry.inode)?;
            Some(RawListeningSocket {
                port: entry.port,
                bind_addr: entry.bind_addr,
                pid: *pid,
                process_name: process_name.clone(),
            })
        })
        .collect()
}

#[cfg(target_os = "linux")]
fn map_linux_socket_inodes(wanted: &HashSet<u64>) -> HashMap<u64, (u32, Option<String>)> {
    let mut owners = HashMap::new();
    let Ok(proc_entries) = std::fs::read_dir("/proc") else {
        return owners;
    };
    for entry in proc_entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        let fd_dir = entry.path().join("fd");
        let Ok(fds) = std::fs::read_dir(&fd_dir) else {
            continue;
        };
        let mut comm: Option<Option<String>> = None;
        for fd in fds.flatten() {
            let Ok(target) = std::fs::read_link(fd.path()) else {
                continue;
            };
            let Some(target_str) = target.to_str() else {
                continue;
            };
            let Some(inode) = target_str
                .strip_prefix("socket:[")
                .and_then(|rest| rest.strip_suffix(']'))
                .and_then(|num| num.parse::<u64>().ok())
            else {
                continue;
            };
            if wanted.contains(&inode) && !owners.contains_key(&inode) {
                let name = comm.get_or_insert_with(|| {
                    std::fs::read_to_string(entry.path().join("comm"))
                        .ok()
                        .map(|s| s.trim().to_owned())
                        .filter(|s| !s.is_empty())
                });
                owners.insert(inode, (pid, name.clone()));
            }
        }
    }
    owners
}

/// Pure parser for Linux `/proc/net/tcp` and `/proc/net/tcp6` entries in
/// `TCP_LISTEN` (`0A`) state.
#[allow(dead_code)]
fn parse_proc_net_tcp(content: &str, is_v6: bool) -> Vec<ProcListenEntry> {
    let mut entries = Vec::new();
    for line in content.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 10 {
            continue;
        }
        // Column 3 is connection state; 0A = TCP_LISTEN.
        if !cols[3].eq_ignore_ascii_case("0A") {
            continue;
        }
        let Some((addr_hex, port_hex)) = cols[1].split_once(':') else {
            continue;
        };
        let Ok(port) = u16::from_str_radix(port_hex, 16) else {
            continue;
        };
        if port == 0 {
            continue;
        }
        let Ok(inode) = cols[9].parse::<u64>() else {
            continue;
        };
        let Some(bind_addr) = parse_proc_hex_addr(addr_hex, is_v6) else {
            continue;
        };
        entries.push(ProcListenEntry {
            bind_addr,
            port,
            inode,
        });
    }
    entries
}

#[allow(dead_code)]
fn parse_proc_hex_addr(hex: &str, is_v6: bool) -> Option<String> {
    if !is_v6 {
        if hex.len() != 8 {
            return None;
        }
        let raw = u32::from_str_radix(hex, 16).ok()?;
        let bytes = raw.to_ne_bytes();
        // `/proc/net/tcp` prints 32-bit little-endian host order on x86_64/aarch64;
        // `to_le_bytes` matches Linux's little-endian `in_addr` byte order.
        let le = raw.to_le_bytes();
        let _ = bytes;
        return Some(Ipv4Addr::from(le).to_string());
    }
    if hex.len() != 32 {
        return None;
    }
    let mut octets = [0_u8; 16];
    for (idx, word_hex) in hex.as_bytes().chunks_exact(8).enumerate() {
        let word_str = std::str::from_utf8(word_hex).ok()?;
        let word = u32::from_str_radix(word_str, 16).ok()?;
        octets[idx * 4..(idx + 1) * 4].copy_from_slice(&word.to_le_bytes());
    }
    Some(Ipv6Addr::from(octets).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_macos_lsof_listen_output() {
        let sample = "\
p1234
cnode
n127.0.0.1:3000
n[::1]:5173
p5678
cpython3
n*:8080
";
        let parsed = parse_lsof_listen_output(sample);
        assert_eq!(
            parsed,
            vec![
                RawListeningSocket {
                    port: 3000,
                    bind_addr: "127.0.0.1".to_owned(),
                    pid: 1234,
                    process_name: Some("node".to_owned()),
                },
                RawListeningSocket {
                    port: 5173,
                    bind_addr: "::1".to_owned(),
                    pid: 1234,
                    process_name: Some("node".to_owned()),
                },
                RawListeningSocket {
                    port: 8080,
                    bind_addr: "0.0.0.0".to_owned(),
                    pid: 5678,
                    process_name: Some("python3".to_owned()),
                },
            ]
        );
    }

    #[test]
    fn parses_linux_proc_net_tcp_and_tcp6() {
        let v4 = "\
  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 0100007F:0BB8 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 12345 1 0000
   1: 00000000:1F90 00000000:0000 01 00000000:00000000 00:00000000 00000000  1000        0 99999 1 0000
";
        let parsed_v4 = parse_proc_net_tcp(v4, false);
        assert_eq!(
            parsed_v4,
            vec![ProcListenEntry {
                bind_addr: "127.0.0.1".to_owned(),
                port: 3000,
                inode: 12345,
            }]
        );

        let v6 = "\
  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 00000000000000000000000001000000:1435 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 54321 1 0000
";
        let parsed_v6 = parse_proc_net_tcp(v6, true);
        assert_eq!(
            parsed_v6,
            vec![ProcListenEntry {
                bind_addr: "::1".to_owned(),
                port: 5173,
                inode: 54321,
            }]
        );
    }

    #[test]
    fn attributes_descendant_listening_sockets_to_owning_pane_only() {
        let pane_a = PaneId::new();
        let pane_b = PaneId::new();
        let mut pane_by_pid = HashMap::new();
        pane_by_pid.insert(100, pane_a);
        pane_by_pid.insert(200, pane_b);

        let mut parents = HashMap::new();
        parents.insert(101, 100);
        parents.insert(102, 101); // grandchild of pane_a
        parents.insert(999, 1); // unrelated system process

        let raw = vec![
            RawListeningSocket {
                port: 8080,
                bind_addr: "127.0.0.1".to_owned(),
                pid: 102,
                process_name: Some("vite".to_owned()),
            },
            RawListeningSocket {
                port: 5432,
                bind_addr: "127.0.0.1".to_owned(),
                pid: 999,
                process_name: Some("postgres".to_owned()),
            },
        ];

        let attributed = attribute_sockets_to_panes(raw, &pane_by_pid, &parents);
        assert_eq!(
            attributed,
            vec![ListeningPort {
                port: 8080,
                bind_addr: "127.0.0.1".to_owned(),
                pid: Some(102),
                process_name: Some("vite".to_owned()),
                pane_id: Some(pane_a),
            }]
        );
    }
}
