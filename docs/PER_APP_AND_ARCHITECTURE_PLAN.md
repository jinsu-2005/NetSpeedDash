# NetSpeed Monitor v3.0 — Deep Architectural & Mathematical Feasibility Plan

## 1. Per-App Click-to-Inspect Breakdown: Math & Feasibility

### 1.1 Real-Time ETW Event Rate, Ring-Buffer & CPU/RAM Budget (`Microsoft-Windows-Kernel-Network`)

NetSpeed Monitor uses the in-kernel **`Microsoft-Windows-Kernel-Network`** ETW provider (`GUID {7dd42a49-5329-4832-8dfd-43d979153a88}`), enabled on a lightweight real-time session (`NetSpeedMonitorNetEtw`, trace mode `EVENT_TRACE_REAL_TIME_MODE | PROCESS_TRACE_MODE_EVENT_RECORD`):

| Event ID | Protocol / Family | Direction | Relevant Fixed Offsets in `EVENT_RECORD.UserData` |
|---|---|---|---|
| `10` / `11` | TCP IPv4 | Send / Recv | `PID` `u32` @ `[0..4]`, `size` `u32` @ `[4..8]`, `daddr` `u32` @ `[8..12]`, `saddr` `u32` @ `[12..16]` |
| `26` / `27` | TCP IPv6 | Send / Recv | `PID` `u32` @ `[0..4]`, `size` `u32` @ `[4..8]`, `daddr` `[8..24]`, `saddr` `[24..40]` |
| `42` / `43` | UDP IPv4 | Send / Recv | `PID` `u32` @ `[0..4]`, `size` `u32` @ `[4..8]`, `daddr` `u32` @ `[8..12]`, `saddr` `u32` @ `[12..16]` |
| `58` / `59` | UDP IPv6 | Send / Recv | `PID` `u32` @ `[0..4]`, `size` `u32` @ `[4..8]`, `daddr` `[8..24]`, `saddr` `[24..40]` |

- **Loopback Exclusion:** Events where source or destination matches IPv4 `127.0.0.0/8` (`(addr & 0x000000FF) == 127` in network byte order or first octet `127`) or IPv6 `::1` (`[0..0, 1]`) are discarded in ~2 ns before hash accumulation so localhost IPC/dev-server traffic never inflates app totals.

#### Throughput-to-Event-Rate Analysis (Assumed MTU ~1,460 B payload; LSO/RSC hardware segmentation considered)

| Link Throughput | Raw Unsegmented (~1,460 B/pkt) | Typical NIC with LSO/RSC (8–64 KB coalesced) | ETW Kernel Ring Buffers (`64 KB × 4..16`) | Estimated CPU on Modern x64 Core |
|---|---|---|---|---|
| **10 Mbps** (~1.25 MB/s) | ~856 ev/s | ~120–856 ev/s | `256 KB` (`64 KB × 4`), <1 buffer/s | **< 0.002% CPU** |
| **100 Mbps** (~12.5 MB/s) | ~8,560 ev/s | ~1,200–8,560 ev/s | `512 KB` (`64 KB × 8`), ~0.2 buffers/s | **< 0.02% CPU** |
| **1 Gbps** (~125 MB/s) | ~85,600 ev/s | ~15,000–45,000 ev/s (RSC/LSO coalescing) | `1,024 KB` (`64 KB × 16`), ~1.5–15 buffers/s | **~0.15%–0.45% CPU** |

Why this stays well within `--bar` budget when enabled:
1. **Batched ETW Kernel Buffers:** Windows flushes complete `64 KB` ETW trace buffers (`FlushTimer = 1s`, `BufferSize = 64 KB`, `MinimumBuffers = 4`, `MaximumBuffers = 16`) rather than waking the consumer thread per packet. Total kernel-buffer memory overhead is **256 KB – 1 MB**.
2. **O(1) PID Cache (`HashMap<u32, CachedProcess>`):** Process handle lookup (`OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` + `QueryFullProcessImageNameW`) runs ONLY on a PID cache miss (or after 60s TTL expiration to guard against PID reuse). Across steady flows, PID cache hit ratio is **> 99.9%**, reducing hot-path work per ETW event to reading 16 bytes + two integer adds in an in-memory `HashMap<(u32, String), (u64, u64)>` protected only by brief batch swaps every 30 seconds.
3. **Zero Cost When Disabled:** When `"Track Per-App Data Usage"` (`enable_per_app_tracker`) is OFF (default), `--bar` does not start `NetSpeedMonitorNetEtw`, allocate ETW buffers, or open process handles (**0 B extra RAM / 0.0% CPU**).

#### 1-Year SQLite Growth & Query Latency (`app_usage.db`)

- **Schema:**
  - `apps(id INTEGER PRIMARY KEY AUTOINCREMENT, exe_name TEXT NOT NULL, exe_path TEXT NOT NULL, display_name TEXT NOT NULL, UNIQUE(exe_name, exe_path))`
  - `app_hourly_usage(hour_ts INTEGER NOT NULL, app_id INTEGER NOT NULL, ssid TEXT NOT NULL, rx_bytes INTEGER NOT NULL DEFAULT 0, tx_bytes INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (hour_ts, app_id, ssid))`
  - `idx_app_hourly_ts ON app_hourly_usage(hour_ts)`
- **Storage Size Over 1 Year:**
  - Suppose **30 active apps/hour** across every hour of a full year:
    $$30 \text{ apps} \times 24 \text{ hours} \times 365 \text{ days} = 262,800 \text{ rows/year}$$
  - At ~48–58 bytes per B-tree row + primary/secondary index overhead in SQLite WAL:
    $$262,800 \times ~58 \text{ B} \approx 15.2 \text{ MB/year}$$
  - In practice desktop PCs rarely average 30 distinct networked processes 24/7 (~8–15 active apps during ~8–12h uptime = ~45k rows/year ≈ **~2.6 MB/year**).
- **Click-to-Inspect Latency (`< 3 ms`):**
  - Clicking an hour, day, week, or month bar maps `bucket_idx` deterministically to `[start_ts, end_ts)`.
  - `WHERE h.hour_ts >= ?1 AND h.hour_ts < ?2` performs an indexed range scan over `idx_app_hourly_ts` (24h/day × 30 apps ≈ ≤720 index entries for a clicked Day bar, ~150 bytes per grouped app result), consistently completing in **0.2 – 2.5 ms** on SQLite WAL.

---

### 1.2 Windows Tracker (`windows_usage.db`): SRUM `SRUDB.dat` vs WinRT

| Dimension | WinRT (`NetworkInformation` / `GetNetworkUsageAsync`) | Windows SRUM ESE (`SRUDB.dat`, `{973F5D5C-1D90-4944-BE8E-24B94231A174}`) |
|---|---|---|
| **Scope** | Per Wi-Fi `ConnectionProfile` total bytes (30-day OS retention) | Per-application + per-user + interface LUID network bytes (30–60 day SRUM history) |
| **Privilege Required** | Standard non-elevated user | **Administrator** (`SeBackupPrivilege` / VSS snapshot + SYSTEM-locked `SRUDB.dat`) |
| **Access Method** | In-process WinRT async APIs + `wlanapi` / `NetworkList` cross-ref | Snapshot `C:\Windows\System32\sru\SRUDB.dat` into `%TEMP%` via `esentutl.exe /y /vss` (hidden), replay logs (`esentutl.exe /r sru /i`), open read-only via Windows built-in **`esent.dll`** (`Win32::Storage::Jet`, zero third-party DLLs), join `SruDbIdMapTable` (`IdIndex` -> `IdBlob` app path/SID) with `{973F5D5C-1D90-4944-BE8E-24B94231A174}` (`AppId`, `TimeStamp` OLE Automation `f64` or `FILETIME`, `BytesRecvd`, `BytesSent`), persist daily totals in `windows_app_daily(date, app_name, exe_path, rx_bytes, tx_bytes)` |
| **Non-Admin Degradation** | Always available | `is_process_elevated() == false` short-circuits immediately; UI shows a concise inline notice noting elevation is needed for Windows SRUM per-app history, paired with a 1-click **"Enable Elevated Task"** action (`schtasks /Create /F /TN "NetSpeedMonitorBar" /TR "\"<exe>\" --bar" /SC ONLOGON /RL HIGHEST` via UAC prompt) and toggleable App Tracker ETW capture |

---

## 2. Install-Folder Database & Permission Strategy

- **Target Storage Root (`AppConfig::data_dir()`):**
  - Default root is **`exe_dir`** (`std::env::current_exe()?.parent()`), co-locating `config.toml`, `app_usage.db`, and `windows_usage.db` cleanly alongside `netspeed.exe` (`portable / self-contained install folder`).
  - **Runtime Safety Check (`SQLITE_READONLY` Prevention):** At initialization (cached via `OnceLock<PathBuf>`), `data_dir()` verifies writeability by creating/removing a zero-byte probe file (`.write_probe_<pid>`). If `exe_dir` is genuinely read-only (e.g., locked corporate share or read-only volume), it falls back cleanly to `%LOCALAPPDATA%\NetSpeed Monitor`.
  - **Legacy Data Migration:** On first startup (before opening DBs/config), `migrate_legacy_data_if_needed()` checks `%LOCALAPPDATA%\NetPulse` (`config.toml`, `app_usage.db`, `windows_usage.db` + `-wal`/`-shm` if present and destination missing) and copies them cleanly into the new install folder without overwriting newer data.
- **Setup Wizard Guarantees (`installer/NetSpeedMonitor.iss`):**
  1. Defaults installation to per-user writable path **`{localappdata}\Programs\NetSpeed Monitor`** (`PrivilegesRequired=lowest`, overrides allowed on dialog).
  2. Explicitly sets **`[Dirs] Name: "{app}"; Permissions: users-modify`** so even if the user chooses `C:\Program Files\NetSpeed Monitor` or another custom directory, standard user sessions can open SQLite WAL (`-wal` / `-shm`) and write atomic `.tmp` -> `config.toml` updates with **zero `SQLITE_READONLY` failures**.
