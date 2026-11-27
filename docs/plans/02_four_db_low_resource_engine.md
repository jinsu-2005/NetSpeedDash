# Plan 02 — 4-DB Low-Resource Storage Engine, Live History, Exact Hit-Testing & Top `Live Active Apps` Tab

**Target Files:** `src/config.rs`, `src/db/mod.rs`, `src/db/live_db.rs` (new), `src/db/network_db.rs` (refactored from `app_db.rs`), `src/db/apps_db.rs` (new), `src/db/windows_db.rs`, `src/dashboard/chart_render.rs`, `src/dashboard/egui_graph.rs`, `src/dashboard/mod.rs`, `ui/overview_view.slint`, `ui/usage_view.slint`

---

## 1. Store-Safe `data_dir()` & 4-Database Architecture

### 1.1 Writable `data_dir()` Resolution (`src/config.rs`)
- **Primary:** `<install_dir>\data\` (e.g. `%LOCALAPPDATA%\Programs\NetSpeed Monitor\data\`).
- **Automatic Fallback:** `%LOCALAPPDATA%\NetSpeed Monitor\data\` if `<install_dir>` is read-only (`C:\Program Files`, Microsoft Store / MSIX container).
- Tested once at startup via atomic write-probe (`OnceLock<PathBuf>`), guaranteeing zero `SQLITE_READONLY` failures.
- Stores `config.toml`, `bar_status.json`, `elevated_setup_status.json`, `net_debug.log`, and the 4 SQLite WAL DBs cleanly inside `data_dir()`.

### 1.2 Four Purpose-Separated WAL SQLite Databases (Zero Lock Contention)

| # | Database File | Primary Writer | Schema & Indexes | Flush Cadence | Size Budget |
| --- | --- | --- | --- | --- | --- |
| 1 | **`live_history.db`** | `--bar` (30s batch + exit) | `live_samples(ts_sec INTEGER PRIMARY KEY, rx_bps INTEGER NOT NULL, tx_bps INTEGER NOT NULL)` | Every **30s** + exit | **< 500 KB** (auto-pruned to retention window, max 180m = 10,800 rows) |
| 2 | **`network_usage.db`** | `--bar` (30s batch + exit) + speed test saves | `meta(key TEXT PRIMARY KEY, value TEXT)`, `hourly_usage(hour_ts INTEGER, ssid TEXT, rx_bytes INTEGER, tx_bytes INTEGER, PRIMARY KEY(hour_ts, ssid))`, `speed_tests(...)` | Every **30s** + exit | ~1–3 MB/yr |
| 3 | **`apps_usage.db`** | `--bar` ETW (30s batch + exit) | `apps(id INTEGER PRIMARY KEY AUTOINCREMENT, exe_name TEXT UNIQUE NOT NULL, exe_path TEXT NOT NULL, display_name TEXT NOT NULL)`, `app_usage_buckets(bucket_ts INTEGER NOT NULL, app_id INTEGER NOT NULL, ssid TEXT NOT NULL, rx_bytes INTEGER NOT NULL, tx_bytes INTEGER NOT NULL, PRIMARY KEY(bucket_ts, app_id, ssid))` + `idx_aub_bucket(bucket_ts)` + `idx_aub_ssid_bucket(ssid, bucket_ts)` | Every **30s** + exit (ONLY when ETW active) | ~5–15 MB/yr |
| 4 | **`windows_usage.db`** | `--dashboard` WinRT sync | `daily_usage`, `today_hourly`, `sync_meta` (30-day Windows OS cache only) | On Dashboard open / manual Refresh | < 200 KB |

All 4 DBs enforce: `PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA busy_timeout = 3000; PRAGMA temp_store = MEMORY;`.

### 1.3 Resource Budget Proof
- **`--bar` RAM:** Fixed ring buffer (`10,800` samples × `24 bytes` = `259 KB`), pending delta maps (`< 64 KB`), cached Direct2D surface (`~1.5 MB`) -> **< 8 MB total RAM**, **< 0.5% CPU**, **0% GPU**.
- **SSD Disk I/O:** One single `BEGIN IMMEDIATE ... COMMIT` transaction per DB every **30 seconds** (`120 writes/hr` vs `3,600/hr` = **96.7% less SSD wear**). Auto-pruning piggybacks inside the 30s transaction.
- **Dashboard Idle GPU/RAM:** Leaving `Live Monitor` destroys `EguiLiveGraphRenderer` (`egui::Context` + font atlas + pixel buffers) and clears `AppState.spline_chart = Image::default()` immediately -> **0% idle GPU & 0 bytes graph RAM**. Closing Dashboard terminates the process (`0 MB` RAM).

---

## 2. Live Monitor & `live_history.db` Polish (Fixing `image_81b5dc.jpg`)

1. **Instant Historical Curve Restoration (`src/db/live_db.rs`):**
   - `--bar` pushes `(ts_sec, rx_bps, tx_bps)` into its fixed-capacity in-memory ring buffer each second and flushes batches to `live_history.db` every 30s and on exit.
   - When `--dashboard` opens, `LiveHistoryDb::load_recent(max_retention_secs)` seeds `LiveGraphShared::rx_hist`/`tx_hist` immediately so `60s`, `3m`, `5m`, `60m`, and `Custom` render real history from second zero.
2. **Timeframes + Custom Picker:**
   - Support **`Last 60s`**, **`Last 3 Min`**, **`Last 5 Min`**, **`Last 60 Min`**, and **`Custom`** (`1–180 min` inline numeric input + Apply).
   - Auto-prune retention = `max(60, configured_custom_minutes).clamp(60, 180)` minutes.
3. **Exact Visual Fixes from `image_81b5dc.jpg`:**
   - **Right X-Axis `"Now"` Clipping (`N` bug):** Increase right plot margin to `36px` (`plot.width = lw - plot.left - 36.0`), align final tick `"Now"` with `Align2::RIGHT_TOP` at `plot.right()`, and leftmost tick with `Align2::LEFT_TOP` at `plot.left`.
   - **Legend Spacing:** Set `horizontal-stretch: 0; alignment: start;` on the `Live Speed` + `● Download` + `● Upload` header cluster in `ui/overview_view.slint` so Download & Upload sit side-by-side tightly right next to `Live Speed`, with the flexible spacer placed AFTER them.
   - **Clean Rounded Y-Axis Ticks:** Switch from 3 bands (`0.2 / 0.5 / 0.8`) to **4 clean quarter intervals** (`0%`, `25%`, `50%`, `75%`, `100%`) using `1-2-4-5-10` ceilings (e.g., `0`, `0.25`, `0.50`, `0.75`, `1.00 MB/s` or `0`, `50`, `100`, `150`, `200 KB/s`).

---

## 3. Data Usage Overhaul (Fixing `image_815c5f.jpg`)

### 3.1 Three Clean Top-Level Switcher Tabs (`ui/usage_view.slint`)
- **`App Tracker`** | **`Windows Tracker (30 Days)`** | **`Live Active Apps`** side-by-side in the top bar.
- **`Live Active Apps` Tab:**
  - Dedicated Task-Manager-style live table refreshing every **1s ONLY while open** (`0%` CPU on all other tabs).
  - Columns: App Badge + Friendly Name + `.exe` | Active Network/SSID | Live `↓` | Live `↑` | **Live Total** | Session Total.
  - Hides `0 B/s` idle apps by default with a `"Show idle apps"` toggle, plus a clean inline Fluent InfoBar + **`Enable Elevated Service`** button if ETW is inactive.

### 3.2 Exact `PlotRect` Hit-Testing & Strict Zero-Data Guard (`src/dashboard/chart_render.rs`, `src/dashboard/mod.rs`)
- One shared `PlotRect` for rendering, hover hit-testing, click selection, and tooltip positioning.
- **Strict Zero-Data Guard:**
  - Any bucket with `bytes_received + bytes_sent == 0` is **non-hoverable and non-selectable** (never shows hover glow, tooltip, or selection outline on empty hours/days/months).
  - Clicking empty plot space, a 0-byte slot, the already-selected bar, or switching views/timeframes cleanly clears selection (`usage_selected_bucket_idx = -1`).
- **Tooltip Order:** Always renders **Total (`↓ + ↑`) FIRST** (prominent primary row), followed by `↓ Download` and `↑ Upload`.

### 3.3 Synchronized Click-to-Filter (BOTH Wi-Fi Networks AND App Breakdown)
- **Fixes the exact bug in `image_815c5f.jpg`** where clicking `Nov 25 17:00–18:00` filtered App Usage Breakdown while Wi-Fi Networks stayed on full-day totals:
  - Add `NetworkUsageDb::query_networks_for_range(start_ts, end_ts) -> Vec<WifiUsageSummary>`.
  - Add `AppsUsageDb::query_apps_for_range(start_ts, end_ts, ssid_filter) -> Vec<AppUsageRow>`.
  - **When a non-empty bar IS clicked:**
    - **Wi-Fi Networks** immediately filters to ONLY networks with `> 0 bytes` during that exact clicked hour/day/month (`Wi-Fi Networks — Nov 25 17:00–18:00`).
    - **App Usage Breakdown** immediately shows ranked apps used during that exact clicked period (`App Usage Breakdown — Nov 25 17:00–18:00`), also honoring any active Wi-Fi SSID filter!
  - **When NO bar is clicked (Unselected):**
    - **Wi-Fi Networks** displays all `> 0 byte` networks for the active `Day`/`Week`/`Month`/`Year`.
    - **App Usage Breakdown** displays top apps across the entire active period (GlassWire/Task Manager best practice — immediately informative without requiring a click first!).
  - **Windows Tracker (30 Days):** Pure <1 ms slicing of `windows_usage.db` (`Today`, `7 Days`, `30 Days`, clamped `Custom`) with synchronized Wi-Fi Networks click filtering and 0-byte bar rejection.
