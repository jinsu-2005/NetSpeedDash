use crate::config::AdapterFilterMode;
use std::collections::HashMap;
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_SUCCESS, NO_ERROR};
use windows::Win32::NetworkManagement::IpHelper::{
    FreeMibTable, GetAdaptersAddresses, GetIfTable2, GAA_FLAG_INCLUDE_PREFIX,
    IP_ADAPTER_ADDRESSES_LH, MIB_IF_ROW2, MIB_IF_TABLE2, MIB_IF_TYPE_LOOPBACK,
};
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};

const IF_TYPE_TUNNEL: u32 = 131;

#[derive(Debug, Clone)]
pub struct AdapterInfo {
    pub guid: String,
    pub luid: u64,
    pub alias: String,
    pub description: String,
    pub if_type: u32,
    pub is_physical: bool,
    pub is_vpn_or_virtual: bool,
    pub is_up: bool,
    pub link_speed_mbps: f64,
    pub local_ipv4: String,
}

#[derive(Debug, Clone, Default)]
pub struct SpeedSample {
    pub rx_bytes_per_sec: f64,
    pub tx_bytes_per_sec: f64,
    pub delta_rx_bytes: u64,
    pub delta_tx_bytes: u64,
    pub active_adapter_name: String,
    pub active_link_speed_mbps: f64,
    pub local_ipv4: String,
    pub adapter_status: String,
    pub has_active_network: bool,
    pub ping_ms: Option<f64>,
}

struct MibIfTable2Guard(*mut MIB_IF_TABLE2);

impl Drop for MibIfTable2Guard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Table pointer was allocated by GetIfTable2.
            unsafe { FreeMibTable(self.0 as *const _) };
        }
    }
}

fn wide_buf_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end]).trim().to_string()
}

fn format_guid(g: &windows::core::GUID) -> String {
    format!(
        "{{{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}",
        g.data1,
        g.data2,
        g.data3,
        g.data4[0],
        g.data4[1],
        g.data4[2],
        g.data4[3],
        g.data4[4],
        g.data4[5],
        g.data4[6],
        g.data4[7],
    )
}

fn is_virtual_or_vpn_name(alias: &str, desc: &str) -> bool {
    let combined = format!("{} {}", alias.to_ascii_lowercase(), desc.to_ascii_lowercase());
    const PATTERNS: &[&str] = &[
        "wintun",
        "wireguard",
        "tap-windows",
        "openvpn",
        "nordlynx",
        "tailscale",
        "zerotier",
        "vethernet",
        "hyper-v",
        "vmware",
        "virtualbox",
        "bluetooth",
        "teredo",
        "isatap",
        "wan miniport",
        "kernel debug",
        "qos packet",
        "wfp ",
        "lightweight filter",
        "npcap",
        "virtual adapter",
        "microsoft wi-fi direct",
    ];
    PATTERNS.iter().any(|p| combined.contains(p))
}

pub fn get_local_ipv4_map() -> HashMap<u64, String> {
    let mut map = HashMap::new();
    let mut size: u32 = 64 * 1024;
    let mut buf = vec![0u8; size as usize];

    for _ in 0..4 {
        let ptr = buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH;
        let ret = unsafe {
            GetAdaptersAddresses(
                AF_INET.0 as u32,
                GAA_FLAG_INCLUDE_PREFIX,
                None,
                Some(ptr),
                &mut size,
            )
        };
        if ret == ERROR_SUCCESS.0 {
            let mut cur = ptr;
            while !cur.is_null() {
                // SAFETY: Valid linked list node inside `buf` populated by GetAdaptersAddresses.
                let node = unsafe { &*cur };
                let luid = unsafe { node.Luid.Value };
                let mut unicast = node.FirstUnicastAddress;
                while !unicast.is_null() {
                    let ua = unsafe { &*unicast };
                    let sa = ua.Address.lpSockaddr;
                    if !sa.is_null() && unsafe { (*sa).sa_family } == AF_INET {
                        let sin = unsafe { &*(sa as *const SOCKADDR_IN) };
                        let raw = unsafe { sin.sin_addr.S_un.S_addr };
                        let octets = raw.to_ne_bytes();
                        let ip = format!("{}.{}.{}.{}", octets[0], octets[1], octets[2], octets[3]);
                        if !ip.starts_with("127.")
                            && !ip.starts_with("169.254.")
                            && ip != "0.0.0.0"
                        {
                            map.entry(luid).or_insert(ip);
                            break;
                        }
                    }
                    unicast = ua.Next;
                }
                cur = node.Next;
            }
            break;
        } else if ret == ERROR_BUFFER_OVERFLOW.0 {
            buf.resize(size as usize, 0);
        } else {
            break;
        }
    }

    map
}

pub fn enumerate_adapters() -> Vec<AdapterInfo> {
    let mut table_ptr: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
    let err = unsafe { GetIfTable2(&mut table_ptr) };
    if err != NO_ERROR || table_ptr.is_null() {
        return Vec::new();
    }
    let _guard = MibIfTable2Guard(table_ptr);

    let ipv4_map = get_local_ipv4_map();
    let num_entries = unsafe { (*table_ptr).NumEntries } as usize;
    let rows: &[MIB_IF_ROW2] =
        unsafe { std::slice::from_raw_parts((*table_ptr).Table.as_ptr(), num_entries) };

    let mut result = Vec::new();
    for row in rows {
        if row.Type == MIB_IF_TYPE_LOOPBACK || row.Type == IF_TYPE_TUNNEL {
            continue;
        }
        // Bit 0: HardwareInterface, Bit 1: FilterInterface (per netioapi.h)
        let bitfield = row.InterfaceAndOperStatusFlags._bitfield;
        let is_hardware = (bitfield & 0x01) != 0;
        let is_filter = (bitfield & 0x02) != 0;
        if is_filter {
            continue;
        }

        let alias = wide_buf_to_string(&row.Alias);
        let description = wide_buf_to_string(&row.Description);
        let is_vpn_or_virtual = !is_hardware || is_virtual_or_vpn_name(&alias, &description);
        let is_up = row.OperStatus == IfOperStatusUp;
        let luid = unsafe { row.InterfaceLuid.Value };
        let guid = format_guid(&row.InterfaceGuid);

        let max_bps = row.ReceiveLinkSpeed.max(row.TransmitLinkSpeed);
        let link_speed_mbps = if max_bps == u64::MAX {
            0.0
        } else {
            max_bps as f64 / 1_000_000.0
        };

        let local_ipv4 = ipv4_map.get(&luid).cloned().unwrap_or_default();

        result.push(AdapterInfo {
            guid,
            luid,
            alias,
            description,
            if_type: row.Type,
            is_physical: is_hardware && !is_vpn_or_virtual,
            is_vpn_or_virtual,
            is_up,
            link_speed_mbps,
            local_ipv4,
        });
    }

    result.sort_by(|a, b| {
        b.is_up
            .cmp(&a.is_up)
            .then_with(|| b.is_physical.cmp(&a.is_physical))
            .then_with(|| a.alias.cmp(&b.alias))
    });
    result
}

pub struct SpeedMonitor {
    prev_counters: HashMap<u64, (u64, u64, Instant)>,
    cached_ipv4: HashMap<u64, String>,
    last_ipv4_refresh: Instant,
}

impl Default for SpeedMonitor {
    fn default() -> Self {
        Self::new()
    }
}

impl SpeedMonitor {
    pub fn new() -> Self {
        Self {
            prev_counters: HashMap::new(),
            cached_ipv4: get_local_ipv4_map(),
            last_ipv4_refresh: Instant::now(),
        }
    }

    pub fn sample(&mut self, filter: &AdapterFilterMode) -> SpeedSample {
        let now = Instant::now();
        if self.last_ipv4_refresh.elapsed() >= Duration::from_secs(10) {
            self.cached_ipv4 = get_local_ipv4_map();
            self.last_ipv4_refresh = now;
        }

        let mut table_ptr: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
        let err = unsafe { GetIfTable2(&mut table_ptr) };
        if err != NO_ERROR || table_ptr.is_null() {
            return SpeedSample {
                adapter_status: "Unavailable".to_string(),
                ..Default::default()
            };
        }
        let _guard = MibIfTable2Guard(table_ptr);

        let num_entries = unsafe { (*table_ptr).NumEntries } as usize;
        let rows: &[MIB_IF_ROW2] =
            unsafe { std::slice::from_raw_parts((*table_ptr).Table.as_ptr(), num_entries) };

        let mut total_rx_rate = 0.0f64;
        let mut total_tx_rate = 0.0f64;
        let mut total_rx_delta = 0u64;
        let mut total_tx_delta = 0u64;
        let mut best_adapter_name = String::new();
        let mut best_link_mbps = 0.0f64;
        let mut best_ipv4 = String::new();
        let mut best_traffic = -1.0f64;
        let mut any_up = false;

        // Track best active physical adapter globally as a reliable fallback for Local IP / Link
        // status whenever a pinned adapter is down or hasn't acquired an IPv4 address yet.
        let mut any_physical_up = false;
        let mut fallback_adapter_name = String::new();
        let mut fallback_link_mbps = 0.0f64;
        let mut fallback_ipv4 = String::new();
        let mut fallback_score = -1.0f64;

        let mut active_luids = Vec::with_capacity(num_entries);
        let mut refreshed_ipv4_this_tick = false;

        for row in rows {
            if row.Type == MIB_IF_TYPE_LOOPBACK {
                continue;
            }
            let bitfield = row.InterfaceAndOperStatusFlags._bitfield;
            let is_hardware = (bitfield & 0x01) != 0;
            let is_filter = (bitfield & 0x02) != 0;
            if is_filter {
                continue;
            }

            let luid = unsafe { row.InterfaceLuid.Value };
            let guid = format_guid(&row.InterfaceGuid);
            let alias = wide_buf_to_string(&row.Alias);
            let desc = wide_buf_to_string(&row.Description);
            let is_up = row.OperStatus == IfOperStatusUp;
            let is_physical_candidate =
                row.Type != IF_TYPE_TUNNEL && is_hardware && !is_virtual_or_vpn_name(&alias, &desc);

            if is_up && is_physical_candidate {
                any_physical_up = true;
                if !self.cached_ipv4.contains_key(&luid)
                    && !refreshed_ipv4_this_tick
                    && self.last_ipv4_refresh.elapsed() >= Duration::from_secs(2)
                {
                    self.cached_ipv4 = get_local_ipv4_map();
                    self.last_ipv4_refresh = now;
                    refreshed_ipv4_this_tick = true;
                }
                let ip_fb = self.cached_ipv4.get(&luid).cloned().unwrap_or_default();
                let max_bps_fb = row.ReceiveLinkSpeed.max(row.TransmitLinkSpeed);
                let link_fb = if max_bps_fb == u64::MAX {
                    0.0
                } else {
                    max_bps_fb as f64 / 1_000_000.0
                };
                let sc = if !ip_fb.is_empty() { 10.0 } else { 0.0 }
                    + if link_fb >= 1.0 { 1.0 } else { 0.0 };
                if sc > fallback_score {
                    fallback_score = sc;
                    fallback_adapter_name = if !alias.is_empty() {
                        alias.clone()
                    } else {
                        desc.clone()
                    };
                    fallback_link_mbps = link_fb;
                    fallback_ipv4 = ip_fb;
                }
            }

            let include = match filter {
                AdapterFilterMode::VpnAwarePhysical => is_physical_candidate,
                AdapterFilterMode::AllActive => {
                    !alias.to_ascii_lowercase().contains("wfp")
                        && !desc.to_ascii_lowercase().contains("lightweight filter")
                }
                AdapterFilterMode::Pinned(pinned_guid) => {
                    guid.eq_ignore_ascii_case(pinned_guid) || alias == *pinned_guid
                }
            };

            if !include {
                continue;
            }

            active_luids.push(luid);

            if !is_up {
                continue;
            }
            any_up = true;

            let in_octets = row.InOctets;
            let out_octets = row.OutOctets;

            let (rx_rate, tx_rate, rx_delta, tx_delta) = if let Some(&(prev_in, prev_out, prev_time)) =
                self.prev_counters.get(&luid)
            {
                let dt = now.duration_since(prev_time).as_secs_f64();
                if dt > 0.05 && dt <= 15.0 && in_octets >= prev_in && out_octets >= prev_out {
                    let dr = in_octets - prev_in;
                    let dt_bytes = out_octets - prev_out;
                    (dr as f64 / dt, dt_bytes as f64 / dt, dr, dt_bytes)
                } else {
                    (0.0, 0.0, 0, 0)
                }
            } else {
                (0.0, 0.0, 0, 0)
            };

            self.prev_counters.insert(luid, (in_octets, out_octets, now));

            total_rx_rate += rx_rate;
            total_tx_rate += tx_rate;
            total_rx_delta = total_rx_delta.saturating_add(rx_delta);
            total_tx_delta = total_tx_delta.saturating_add(tx_delta);

            let combined_rate = rx_rate + tx_rate;
            if !self.cached_ipv4.contains_key(&luid)
                && !refreshed_ipv4_this_tick
                && self.last_ipv4_refresh.elapsed() >= Duration::from_secs(2)
            {
                self.cached_ipv4 = get_local_ipv4_map();
                self.last_ipv4_refresh = now;
                refreshed_ipv4_this_tick = true;
            }
            let ip = self.cached_ipv4.get(&luid).cloned().unwrap_or_default();
            let score = combined_rate + if !ip.is_empty() { 1.0 } else { 0.0 };
            if score > best_traffic {
                best_traffic = score;
                best_adapter_name = if !alias.is_empty() { alias } else { desc };
                let max_bps = row.ReceiveLinkSpeed.max(row.TransmitLinkSpeed);
                best_link_mbps = if max_bps == u64::MAX {
                    0.0
                } else {
                    max_bps as f64 / 1_000_000.0
                };
                best_ipv4 = ip;
            }
        }

        self.prev_counters
            .retain(|k, _| active_luids.contains(k));

        let effective_up = any_up || any_physical_up;
        if best_adapter_name.is_empty() && !fallback_adapter_name.is_empty() {
            best_adapter_name = fallback_adapter_name;
        }
        if best_link_mbps < 1.0 && fallback_link_mbps >= 1.0 {
            best_link_mbps = fallback_link_mbps;
        }
        if best_ipv4.is_empty() {
            if !fallback_ipv4.is_empty() {
                best_ipv4 = fallback_ipv4;
            } else if effective_up {
                if !refreshed_ipv4_this_tick
                    && self.last_ipv4_refresh.elapsed() >= Duration::from_secs(2)
                {
                    self.cached_ipv4 = get_local_ipv4_map();
                    self.last_ipv4_refresh = now;
                }
                if let Some(ip) = self.cached_ipv4.values().next() {
                    best_ipv4 = ip.clone();
                }
            }
        }

        SpeedSample {
            rx_bytes_per_sec: total_rx_rate,
            tx_bytes_per_sec: total_tx_rate,
            delta_rx_bytes: total_rx_delta,
            delta_tx_bytes: total_tx_delta,
            active_adapter_name: if best_adapter_name.is_empty() {
                "No Active Adapter".to_string()
            } else {
                best_adapter_name
            },
            active_link_speed_mbps: best_link_mbps,
            local_ipv4: if best_ipv4.is_empty() {
                "—".to_string()
            } else {
                best_ipv4
            },
            adapter_status: if effective_up {
                "Connected".to_string()
            } else {
                "Disconnected".to_string()
            },
            has_active_network: effective_up,
            ping_ms: None,
        }
    }
}

pub fn measure_ping_ms() -> Option<f64> {
    let targets: [SocketAddr; 2] = [
        "1.1.1.1:443".parse().ok()?,
        "8.8.8.8:53".parse().ok()?,
    ];
    let timeout = Duration::from_millis(650);
    for addr in targets {
        let start = Instant::now();
        if TcpStream::connect_timeout(&addr, timeout).is_ok() {
            return Some(start.elapsed().as_secs_f64() * 1000.0);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enumerate_and_sample_physical_smoke() {
        let adapters = enumerate_adapters();
        let mut monitor = SpeedMonitor::new();
        let sample1 = monitor.sample(&AdapterFilterMode::VpnAwarePhysical);
        let sample2 = monitor.sample(&AdapterFilterMode::AllActive);
        assert!(!sample1.adapter_status.is_empty());
        assert!(!sample2.adapter_status.is_empty());
        // Even with a stale/disconnected pinned GUID, if any physical adapter is up we must
        // fall back cleanly for Connected status and valid non-loopback/non-APIPA IPv4.
        let sample_stale = monitor.sample(&AdapterFilterMode::Pinned(
            "{00000000-0000-0000-0000-000000000000}".to_string(),
        ));
        if sample1.has_active_network {
            assert!(sample_stale.has_active_network);
            assert_eq!(sample_stale.adapter_status, "Connected");
            assert!(!sample_stale.local_ipv4.starts_with("127."));
            assert!(!sample_stale.local_ipv4.starts_with("169.254."));
        }
        for a in &adapters {
            assert!(a.if_type != MIB_IF_TYPE_LOOPBACK);
        }
    }
}
