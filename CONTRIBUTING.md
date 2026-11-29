# Contributing to NetSpeedDash

Thank you for helping improve **NetSpeedDash**! Whether you are fixing a Windows 11 taskbar edge case, improving localization, optimizing resource usage, or reporting a bug, contributions are warmly welcomed. Please follow our [Code of Conduct](CODE_OF_CONDUCT.md) in all interactions.

## License & Distribution Permission

NetSpeedDash source code is licensed under the **GNU General Public License v3.0 ([LICENSE](LICENSE))** with a separate trademark notice ([LICENSE-brand.txt](LICENSE-brand.txt)) covering only the NetSpeedDash name, logo, and icon assets.

By submitting a Pull Request that is merged into `https://github.com/jinsu-2005/NetSpeedDash`, you affirm that your contribution is your original work (or properly licensed for inclusion) and grant **Jinsu J** permission to distribute your merged contribution across all official NetSpeedDash release channels — including **GitHub Releases**, **WinGet**, and **Microsoft Store** builds.

---

## Development Setup (Windows 11 x64)

1. Install **Rust** (`x86_64-pc-windows-msvc`) via [rustup.rs](https://rustup.rs/) and Visual Studio C++ Build Tools.
2. Fork and clone the repository:
   ```powershell
   git clone https://github.com/<your-username>/NetSpeedDash.git
   cd NetSpeedDash
   ```
3. Verify the default build, Microsoft Store feature build, and release test suite pass with **0 warnings**:
   ```powershell
   cargo check --features msstore
   cargo build --release
   cargo test --release
   ```

---

## Core Engineering Invariants

1. **Strict Dual-Process Isolation:** Code under `src/bar/` must never import `slint`, `egui`, `window_vibrancy`, or `rfd`, and must never run auto-update checks.
2. **Zero UI-Thread Blocking:** Never run WinRT queries, HTTP requests, file dialogs, or `schtasks` on the UI thread; run them on worker threads and update UI via `slint::invoke_from_event_loop`.
3. **RAII Win32 Resource Safety:** Wrap every owned Win32/COM handle (`HWND`, `HDC`, `HBITMAP`, `HANDLE`, `HKEY`, `MIB_IF_TABLE2`) in a `Drop` guard with zero per-tick Direct2D/GDI allocations or leaks.
4. **Local-Only Privacy:** Never add telemetry, analytics, or unsolicited network requests.

---

## Submitting a Pull Request

1. Create a focused branch (`git checkout -b fix/taskbar-dpi-offset`).
2. Keep commits scoped; never commit build outputs (`target/`, `dist/`), local databases (`*.db*`), `_bug_report/`, or `config.toml`.
3. Add or update unit tests and confirm `cargo build --release` (0 warnings), `cargo check --features msstore` (0 warnings), and `cargo test --release` pass.
4. Open a Pull Request against `main`.
