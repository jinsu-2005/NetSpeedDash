## Summary
Briefly explain what this Pull Request fixes or adds and why.

Related issue (if any): Closes #

## Changes Made
- 
- 

## Verification Checklist
- [ ] `cargo build --release` succeeds with **0 errors and 0 warnings**
- [ ] `cargo test --release` passes 100%
- [ ] `src/bar/` does **not** import `slint`, `egui`, `window_vibrancy`, `rfd`, or `updater`
- [ ] No UI-thread blocking (WinRT, HTTP, `schtasks`, and dialogs run on background threads)
- [ ] No private databases (`*.db*`), `config.toml`, `target/`, or `dist/` binaries committed
- [ ] I confirm this contribution complies with Section 3 of `LICENSE.txt` (Contributor License Agreement)

## Screenshots (if UI changed)
Attach before/after screenshots for dark and light themes if applicable.
