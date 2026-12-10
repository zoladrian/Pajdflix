//! OS-level outbound traffic monitor for this process (and its children).
//!
//! On Windows this uses IP Helper `GetExtendedTcpTable` +
//! `GetPerTcpConnectionEStats` (TCP data bytes out). It does **not** inspect
//! other users' processes and is not a packet sniffer.

use std::time::Duration;

/// Spawn the background sampler. Safe to call on every platform; non-Windows
/// logs once that OS upload monitoring is unavailable here.
pub fn spawn() -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        run().await;
    })
}

async fn run() {
    #[cfg(windows)]
    {
        windows::run_windows().await;
    }
    #[cfg(not(windows))]
    {
        tracing::info!(
            "process network upload monitor skipped (Windows IP Helper only in this build)"
        );
    }
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::{
        collections::{HashMap, HashSet},
        mem::{size_of, size_of_val},
        ptr,
        time::Instant,
    };

    use windows_sys::Win32::{
        Foundation::{CloseHandle, ERROR_INSUFFICIENT_BUFFER, INVALID_HANDLE_VALUE, NO_ERROR},
        NetworkManagement::IpHelper::{
            GetExtendedTcpTable, GetPerTcp6ConnectionEStats, GetPerTcpConnectionEStats,
            SetPerTcp6ConnectionEStats, SetPerTcpConnectionEStats, MIB_TCP6ROW,
            MIB_TCP6ROW_OWNER_PID, MIB_TCP6TABLE_OWNER_PID, MIB_TCPROW_LH, MIB_TCPROW_LH_0,
            MIB_TCPROW_OWNER_PID, MIB_TCPTABLE_OWNER_PID, MIB_TCP_STATE_ESTAB,
            MIB_TCP_STATE_LISTEN, TCP_ESTATS_DATA_ROD_v0, TCP_ESTATS_DATA_RW_v0,
            TCP_TABLE_OWNER_PID_ALL, TcpConnectionEstatsData,
        },
        Networking::WinSock::{AF_INET, AF_INET6, IN6_ADDR, IN6_ADDR_0},
        System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
            TH32CS_SNAPPROCESS,
        },
    };

    /// Sample cadence — coarse enough to avoid log flood / EStats chatter.
    const SAMPLE_INTERVAL: Duration = Duration::from_secs(10);
    /// Always emit an info line at least this often while the app runs.
    const INFO_INTERVAL: Duration = Duration::from_secs(30);
    /// Sustained TCP payload send above this triggers WARN (catalog GETs are smaller).
    const WARN_SEND_RATE_BPS: f64 = 64.0 * 1024.0;
    /// Also warn on a large absolute burst in one sample window.
    const WARN_SEND_DELTA_BYTES: u64 = 512 * 1024;

    #[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
    enum Family {
        V4,
        V6,
    }

    #[derive(Clone, Debug, Eq, PartialEq, Hash)]
    struct ConnKey {
        family: Family,
        pid: u32,
        local_addr: [u8; 16],
        local_scope: u32,
        local_port: u32,
        remote_addr: [u8; 16],
        remote_scope: u32,
        remote_port: u32,
    }

    #[derive(Clone, Debug)]
    struct ConnState {
        last_bytes_out: u64,
        enabled: bool,
    }

    pub(super) async fn run_windows() {
        let self_pid = std::process::id();
        tracing::info!(
            pid = self_pid,
            sample_interval_secs = SAMPLE_INTERVAL.as_secs(),
            warn_send_rate_bps = WARN_SEND_RATE_BPS,
            "process network upload monitor started (own PID + children; TCP EStats)"
        );

        let mut tracker = Tracker::default();
        let mut last_info = Instant::now()
            .checked_sub(INFO_INTERVAL)
            .unwrap_or_else(Instant::now);
        let mut interval = tokio::time::interval(SAMPLE_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // First tick completes immediately; skip so we do not sample at t=0 twice.
        interval.tick().await;

        loop {
            interval.tick().await;
            let sample = match tokio::task::spawn_blocking({
                let mut tracker = tracker.clone();
                move || {
                    let result = tracker.sample();
                    (tracker, result)
                }
            })
            .await
            {
                Ok((next, Ok(sample))) => {
                    tracker = next;
                    sample
                }
                Ok((next, Err(error))) => {
                    tracker = next;
                    tracing::warn!(%error, "process network upload sample failed");
                    continue;
                }
                Err(error) => {
                    tracing::warn!(%error, "process network upload sampler task failed");
                    continue;
                }
            };

            let due_info = last_info.elapsed() >= INFO_INTERVAL;
            let notable = sample.send_rate_bps >= WARN_SEND_RATE_BPS
                || sample.sent_bytes_delta >= WARN_SEND_DELTA_BYTES
                || sample.outbound_tcp > 0 && due_info
                || due_info;

            if sample.send_rate_bps >= WARN_SEND_RATE_BPS
                || sample.sent_bytes_delta >= WARN_SEND_DELTA_BYTES
            {
                tracing::warn!(
                    pid = self_pid,
                    monitored_pids = sample.monitored_pids,
                    outbound_tcp = sample.outbound_tcp,
                    estats_tcp = sample.estats_tcp,
                    sent_bytes_delta = sample.sent_bytes_delta,
                    send_rate_bps = sample.send_rate_bps,
                    session_sent_bytes = sample.session_sent_bytes,
                    "OS TCP upload above noise threshold for this process tree"
                );
                last_info = Instant::now();
            } else if notable {
                tracing::info!(
                    pid = self_pid,
                    monitored_pids = sample.monitored_pids,
                    outbound_tcp = sample.outbound_tcp,
                    estats_tcp = sample.estats_tcp,
                    sent_bytes_delta = sample.sent_bytes_delta,
                    send_rate_bps = sample.send_rate_bps,
                    session_sent_bytes = sample.session_sent_bytes,
                    "OS process TCP upload sample (headers/catalog noise expected; BT PIECE should stay 0)"
                );
                last_info = Instant::now();
            }
        }
    }

    #[derive(Clone, Debug, Default)]
    struct Tracker {
        connections: HashMap<ConnKey, ConnState>,
        session_sent_bytes: u64,
    }

    #[derive(Clone, Debug)]
    struct Sample {
        monitored_pids: usize,
        outbound_tcp: usize,
        estats_tcp: usize,
        sent_bytes_delta: u64,
        send_rate_bps: f64,
        session_sent_bytes: u64,
    }

    impl Tracker {
        fn sample(&mut self) -> Result<Sample, String> {
            let started = Instant::now();
            let pids = process_tree_pids(std::process::id())?;
            let monitored_pids = pids.len();
            let rows = collect_owner_rows(&pids)?;
            let outbound_tcp = rows
                .iter()
                .filter(|row| row.state != MIB_TCP_STATE_LISTEN as u32 && row.is_outbound())
                .count();

            let mut seen = HashSet::new();
            let mut delta = 0u64;
            let mut estats_tcp = 0usize;

            for row in &rows {
                if row.state == MIB_TCP_STATE_LISTEN as u32 {
                    continue;
                }
                let key = row.key();
                seen.insert(key.clone());
                let state = self.connections.entry(key.clone()).or_insert(ConnState {
                    last_bytes_out: 0,
                    enabled: false,
                });
                if !state.enabled {
                    if row.enable_estats() {
                        state.enabled = true;
                    } else {
                        continue;
                    }
                }
                let Some(bytes_out) = row.read_bytes_out() else {
                    continue;
                };
                estats_tcp += 1;
                if bytes_out >= state.last_bytes_out {
                    delta = delta.saturating_add(bytes_out - state.last_bytes_out);
                } else {
                    // Counter reset / offload path — count the new absolute value.
                    delta = delta.saturating_add(bytes_out);
                }
                state.last_bytes_out = bytes_out;
            }

            self.connections.retain(|key, _| seen.contains(key));
            self.session_sent_bytes = self.session_sent_bytes.saturating_add(delta);
            let elapsed = started.elapsed().max(Duration::from_millis(1)).as_secs_f64();
            // Prefer wall interval of the async loop for rate; fall back to sample duration.
            let rate_window = SAMPLE_INTERVAL.as_secs_f64().max(elapsed);
            Ok(Sample {
                monitored_pids,
                outbound_tcp,
                estats_tcp,
                sent_bytes_delta: delta,
                send_rate_bps: delta as f64 / rate_window,
                session_sent_bytes: self.session_sent_bytes,
            })
        }
    }

    #[derive(Clone)]
    struct OwnerRow {
        family: Family,
        pid: u32,
        state: u32,
        local_addr: [u8; 16],
        local_scope: u32,
        local_port: u32,
        remote_addr: [u8; 16],
        remote_scope: u32,
        remote_port: u32,
    }

    impl OwnerRow {
        fn key(&self) -> ConnKey {
            ConnKey {
                family: self.family,
                pid: self.pid,
                local_addr: self.local_addr,
                local_scope: self.local_scope,
                local_port: self.local_port,
                remote_addr: self.remote_addr,
                remote_scope: self.remote_scope,
                remote_port: self.remote_port,
            }
        }

        fn is_outbound(&self) -> bool {
            self.remote_addr != [0u8; 16]
                || self.remote_port != 0
                || self.state == MIB_TCP_STATE_ESTAB as u32
        }

        fn enable_estats(&self) -> bool {
            let rw = TCP_ESTATS_DATA_RW_v0 {
                EnableCollection: true,
            };
            let status = match self.family {
                Family::V4 => {
                    let row = self.as_v4_row();
                    unsafe {
                        SetPerTcpConnectionEStats(
                            &row,
                            TcpConnectionEstatsData,
                            ptr::addr_of!(rw).cast(),
                            0,
                            size_of_val(&rw) as u32,
                            0,
                        )
                    }
                }
                Family::V6 => {
                    let row = self.as_v6_row();
                    unsafe {
                        SetPerTcp6ConnectionEStats(
                            &row,
                            TcpConnectionEstatsData,
                            ptr::addr_of!(rw).cast(),
                            0,
                            size_of_val(&rw) as u32,
                            0,
                        )
                    }
                }
            };
            status == NO_ERROR
        }

        fn read_bytes_out(&self) -> Option<u64> {
            let mut rod = TCP_ESTATS_DATA_ROD_v0::default();
            let status = match self.family {
                Family::V4 => {
                    let row = self.as_v4_row();
                    unsafe {
                        GetPerTcpConnectionEStats(
                            &row,
                            TcpConnectionEstatsData,
                            ptr::null_mut(),
                            0,
                            0,
                            ptr::null_mut(),
                            0,
                            0,
                            ptr::addr_of_mut!(rod).cast(),
                            0,
                            size_of_val(&rod) as u32,
                        )
                    }
                }
                Family::V6 => {
                    let row = self.as_v6_row();
                    unsafe {
                        GetPerTcp6ConnectionEStats(
                            &row,
                            TcpConnectionEstatsData,
                            ptr::null_mut(),
                            0,
                            0,
                            ptr::null_mut(),
                            0,
                            0,
                            ptr::addr_of_mut!(rod).cast(),
                            0,
                            size_of_val(&rod) as u32,
                        )
                    }
                }
            };
            (status == NO_ERROR).then_some(rod.DataBytesOut)
        }

        fn as_v4_row(&self) -> MIB_TCPROW_LH {
            let mut local = 0u32;
            let mut remote = 0u32;
            local |= u32::from(self.local_addr[0]);
            local |= u32::from(self.local_addr[1]) << 8;
            local |= u32::from(self.local_addr[2]) << 16;
            local |= u32::from(self.local_addr[3]) << 24;
            remote |= u32::from(self.remote_addr[0]);
            remote |= u32::from(self.remote_addr[1]) << 8;
            remote |= u32::from(self.remote_addr[2]) << 16;
            remote |= u32::from(self.remote_addr[3]) << 24;
            MIB_TCPROW_LH {
                Anonymous: MIB_TCPROW_LH_0 {
                    dwState: self.state,
                },
                dwLocalAddr: local,
                dwLocalPort: self.local_port,
                dwRemoteAddr: remote,
                dwRemotePort: self.remote_port,
            }
        }

        fn as_v6_row(&self) -> MIB_TCP6ROW {
            MIB_TCP6ROW {
                State: self.state as i32,
                LocalAddr: IN6_ADDR {
                    u: IN6_ADDR_0 {
                        Byte: self.local_addr,
                    },
                },
                dwLocalScopeId: self.local_scope,
                dwLocalPort: self.local_port,
                RemoteAddr: IN6_ADDR {
                    u: IN6_ADDR_0 {
                        Byte: self.remote_addr,
                    },
                },
                dwRemoteScopeId: self.remote_scope,
                dwRemotePort: self.remote_port,
            }
        }
    }

    fn collect_owner_rows(pids: &HashSet<u32>) -> Result<Vec<OwnerRow>, String> {
        let mut rows = Vec::new();
        rows.extend(read_v4_table(pids)?);
        rows.extend(read_v6_table(pids)?);
        Ok(rows)
    }

    fn read_v4_table(pids: &HashSet<u32>) -> Result<Vec<OwnerRow>, String> {
        let buffer = read_extended_tcp_table(AF_INET as u32)?;
        if buffer.len() < size_of::<u32>() {
            return Ok(Vec::new());
        }
        let table = buffer.as_ptr().cast::<MIB_TCPTABLE_OWNER_PID>();
        let count = unsafe { (*table).dwNumEntries } as usize;
        let first = unsafe { ptr::addr_of!((*table).table).cast::<MIB_TCPROW_OWNER_PID>() };
        let mut rows = Vec::with_capacity(count);
        for index in 0..count {
            let entry = unsafe { &*first.add(index) };
            if !pids.contains(&entry.dwOwningPid) {
                continue;
            }
            let mut local_addr = [0u8; 16];
            let mut remote_addr = [0u8; 16];
            local_addr[0..4].copy_from_slice(&entry.dwLocalAddr.to_ne_bytes());
            remote_addr[0..4].copy_from_slice(&entry.dwRemoteAddr.to_ne_bytes());
            rows.push(OwnerRow {
                family: Family::V4,
                pid: entry.dwOwningPid,
                state: entry.dwState,
                local_addr,
                local_scope: 0,
                local_port: entry.dwLocalPort,
                remote_addr,
                remote_scope: 0,
                remote_port: entry.dwRemotePort,
            });
        }
        Ok(rows)
    }

    fn read_v6_table(pids: &HashSet<u32>) -> Result<Vec<OwnerRow>, String> {
        let buffer = read_extended_tcp_table(AF_INET6 as u32)?;
        if buffer.len() < size_of::<u32>() {
            return Ok(Vec::new());
        }
        let table = buffer.as_ptr().cast::<MIB_TCP6TABLE_OWNER_PID>();
        let count = unsafe { (*table).dwNumEntries } as usize;
        let first = unsafe { ptr::addr_of!((*table).table).cast::<MIB_TCP6ROW_OWNER_PID>() };
        let mut rows = Vec::with_capacity(count);
        for index in 0..count {
            let entry = unsafe { &*first.add(index) };
            if !pids.contains(&entry.dwOwningPid) {
                continue;
            }
            rows.push(OwnerRow {
                family: Family::V6,
                pid: entry.dwOwningPid,
                state: entry.dwState,
                local_addr: entry.ucLocalAddr,
                local_scope: entry.dwLocalScopeId,
                local_port: entry.dwLocalPort,
                remote_addr: entry.ucRemoteAddr,
                remote_scope: entry.dwRemoteScopeId,
                remote_port: entry.dwRemotePort,
            });
        }
        Ok(rows)
    }

    fn read_extended_tcp_table(family: u32) -> Result<Vec<u8>, String> {
        let mut size = 0u32;
        let first = unsafe {
            GetExtendedTcpTable(
                ptr::null_mut(),
                &mut size,
                0,
                family,
                TCP_TABLE_OWNER_PID_ALL,
                0,
            )
        };
        if first != ERROR_INSUFFICIENT_BUFFER && first != NO_ERROR {
            return Err(format!("GetExtendedTcpTable size query failed: {first}"));
        }
        if size == 0 {
            return Ok(Vec::new());
        }
        let mut buffer = vec![0u8; size as usize];
        let status = unsafe {
            GetExtendedTcpTable(
                buffer.as_mut_ptr().cast(),
                &mut size,
                0,
                family,
                TCP_TABLE_OWNER_PID_ALL,
                0,
            )
        };
        if status == ERROR_INSUFFICIENT_BUFFER {
            buffer.resize(size as usize, 0);
            let status = unsafe {
                GetExtendedTcpTable(
                    buffer.as_mut_ptr().cast(),
                    &mut size,
                    0,
                    family,
                    TCP_TABLE_OWNER_PID_ALL,
                    0,
                )
            };
            if status != NO_ERROR {
                return Err(format!("GetExtendedTcpTable retry failed: {status}"));
            }
        } else if status != NO_ERROR {
            return Err(format!("GetExtendedTcpTable failed: {status}"));
        }
        buffer.truncate(size as usize);
        Ok(buffer)
    }

    fn process_tree_pids(root: u32) -> Result<HashSet<u32>, String> {
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snapshot == INVALID_HANDLE_VALUE {
            return Err("CreateToolhelp32Snapshot failed".to_owned());
        }
        let mut entries = Vec::new();
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let ok = unsafe { Process32FirstW(snapshot, &mut entry) };
        if ok == 0 {
            unsafe {
                CloseHandle(snapshot);
            }
            return Err("Process32FirstW failed".to_owned());
        }
        loop {
            entries.push((entry.th32ProcessID, entry.th32ParentProcessID));
            if unsafe { Process32NextW(snapshot, &mut entry) } == 0 {
                break;
            }
        }
        unsafe {
            CloseHandle(snapshot);
        }

        let mut selected = HashSet::from([root]);
        let mut grew = true;
        while grew {
            grew = false;
            for &(pid, parent) in &entries {
                if selected.contains(&parent) && selected.insert(pid) {
                    grew = true;
                }
            }
        }
        Ok(selected)
    }
}
