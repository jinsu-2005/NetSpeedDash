# Plan 03 — Windows 11 Fluent Design 2 System, Theme-Tinted Vector Icons, Collapsible Sidebar & Custom HSV+Alpha Color Picker

**Target Files:** `ui/icons.slint` (new), `ui/color_picker.slint` (new), `ui/theme.slint`, `ui/components.slint`, `ui/dashboard.slint`, `ui/themes_studio.slint`, `ui/taskbar_customizer.slint`, `ui/system_settings.slint`, `ui/about_view.slint`, `src/dashboard/vibrancy.rs`, `src/dashboard/chart_render.rs`, `src/config.rs`, `src/dashboard/mod.rs`

---

## 1. Windows 11 Fluent Design 2 / WinUI 3 Architecture Principles

Grounded directly in Microsoft's Fluent 2 / WinUI 3 desktop specifications:
1. **Layered Elevation Over Wireframe Borders:** Depth is created by stepping surface luminance (`Layer 0 Canvas` -> `Layer 1 Card` -> `Layer 2 Nested Control`) paired with whisper-thin neutral strokes (`rgba(255,255,255,0.06)` dark / `rgba(15,23,42,0.07)` light) and subtle top-edge light catch — eliminating harsh bright `1px` box outlines everywhere.
2. **Unified Iconography:** Replace all hardcoded multi-color sidebar/header SVGs with a single coherent **Fluent 2 monochrome/duotone vector icon library** (`ui/icons.slint`, `18×18px` Slint `Path` geometry, `1.6px` stroke) dynamically tinted to `ThemeTokens.text-secondary` (idle), `ThemeTokens.text-primary` (hover), and `ThemeTokens.accent-primary` (active, with subtle filled tint on selection).
3. **NavigationView Collapsible Rail:** Mirrors Windows 11 Settings / Task Manager (`☰` Hamburger toggle, `196px` expanded <-> `56px` condensed icon rail with hover tooltips, automatic compact collapse below `900px` window width).
4. **Zero-Clip Responsive Layout:** Every `ScrollView` binds its inner root width strictly to `self.visible-width` so content NEVER overflows or clips horizontally at narrow (`820×640`) or wide (`1400×900`) sizes, and 2-column control rows collapse gracefully to 1 column when `< 740px`.

---

## 2. Ghost-Free Low-Opacity DWM Transparency (`src/dashboard/vibrancy.rs`, `ui/dashboard.slint`)

### Root Cause of Ghosted Minimize / Maximize / Close Buttons
When `Surface Opacity` is lowered (`35%–90%`) on a frameless `winit`/Slint HWND with `DwmExtendFrameIntoClientArea(-1)`, Windows 11 DWM still composites the standard non-client caption chrome underneath unless `WM_NCCALCSIZE` claims the entire window rect as client area and `WS_CAPTION` is removed cleanly.

### Exact Win32 Fix (`src/dashboard/vibrancy.rs`)
1. Install a safe `SetWindowSubclass` callback (`SUBCLASS_ID = 0x4E53_4D01`, removed cleanly on `WM_NCDESTROY`):
   - On `WM_NCCALCSIZE` when `wParam != 0`:
     - If `IsZoomed(hwnd)` is true, inset `NCCALCSIZE_PARAMS.rgrc[0]` by the monitor work-area frame thickness (`GetSystemMetricsForDpi(SM_CXSIZEFRAME) + SM_CXPADDEDBORDER`) so maximized windows never clip off-screen.
     - Return `LRESULT(0)` — tells DWM there is zero native non-client caption chrome (eliminating ghosted caption buttons 100% even at 35% opacity!) while keeping `WS_THICKFRAME` + `DWMWCP_ROUND` for native Windows 11 rounded corners, snap layouts, and ambient drop shadow.
   - Strip `WS_CAPTION` via `SetWindowLongW(GWL_STYLE)` while preserving `WS_THICKFRAME | WS_MINIMIZEBOX | WS_MAXIMIZEBOX | WS_SYSMENU` + `SWP_FRAMECHANGED`.
2. **Distinct Backdrops & Calibrated Legibility:**
   - Unlock Surface Opacity slider in `ui/themes_studio.slint` to **`35%–100%`** (`0.35..=1.0`, default `0.86` dark / `0.90` light).
   - `Mica` (`DWMSBT_MAINWINDOW`), `Mica Alt` (`DWMSBT_TABBEDWINDOW`), `Acrylic` (`DWMSBT_TRANSIENTWINDOW`), and `Solid` (`DWMSBT_NONE` + opaque `1.0`) become visibly distinct and smooth, while inner `GlassCard` surfaces maintain clean frosted contrast so text stays crisp at every opacity level.

---

## 3. Eight Brand-New Refined Fluent 2 Themes (`src/config.rs`)

Zero muddy gray-navy, zero harsh neon wireframes; every theme defines calibrated **Dark-Taskbar** and **Light-Taskbar** widget base palettes:

### Dark Themes (4)
1. **`midnight-glass` (Default — `Midnight Glass`):** Deep sapphire-slate canvas (`#090D18` -> `#0E1526`), elevated cards (`#121A2E` @ 92%), cool sky-cyan accent (`#38BDF8`), soft indigo upload (`#818CF8`), emerald status (`#34D399`), hairline `#FFFFFF0F`.
2. **`graphite-pro` (`Graphite Pro`):** True neutral Windows 11 Studio charcoal (`#141518` -> `#1A1C20`), elevated cards (`#202227` @ 93%), crisp WinUI blue accent (`#60A5FA`), warm amber upload (`#FBBF24`), hairline `#FFFFFF10`.
3. **`nordic-frost` (`Nordic Frost`):** Calm Arctic slate (`#0F161E` -> `#15202B`), elevated cards (`#1A2634` @ 92%), glacier teal download (`#2DD4BF`), frost-coral upload (`#FB7185`), hairline `#FFFFFF0F`.
4. **`obsidian-velvet` (`Obsidian Velvet`):** Deep true OLED carbon (`#050609` -> `#0A0C12`), elevated cards (`#10131C` @ 95%), luminous electric-violet accent (`#A78BFA`), cyan download (`#22D3EE`), hairline `#FFFFFF10`.

### Light Themes (4)
5. **`fluent-paper` (`Fluent Paper`):** Authentic WinUI 3 Light Mica (`#F3F5F9` -> `#EDF1F7`), pure crisp cards (`#FFFFFF` @ 96%), Windows Cobalt accent (`#2563EB`), royal violet upload (`#7C3AED`), hairline `#0F172A12`.
6. **`porcelain-studio` (`Porcelain Studio`):** Warm architectural porcelain (`#F8F6F2` -> `#F2EFE9`), elevated cream-white cards (`#FFFDFB` @ 96%), deep indigo download (`#4F46E5`), burnt-terracotta upload (`#EA580C`), hairline `#0F172A12`.
7. **`glacier-light` (`Glacier Light`):** Airy cool mint-mist (`#F1F7F6` -> `#E8F2F0`), crisp cards (`#FFFFFF` @ 96%), deep emerald-teal download (`#0D9488`), slate-indigo upload (`#6366F1`), hairline `#0F172A12`.
8. **`rose-quartz` (`Rose Quartz`):** Soft studio blush-alabaster (`#FAF5F8` -> `#F3EBF0`), elevated cards (`#FFFFFF` @ 96%), plum-violet download (`#7C3AED`), rose-berry upload (`#DB2777`), hairline `#0F172A12`.

---

## 4. Collapsible Hamburger (`☰`) Sidebar & Reordered Bottom Controls (`ui/dashboard.slint`, `ui/icons.slint`)

- **Top of Sidebar:** Crisp `☰` Hamburger toggle button (`FluentIcon { kind: "menu"; }`).
- **States:**
  - **Expanded (`196px`):** Active accent indicator pill (`3×16px`), `18×18px` theme-tinted vector `FluentIcon`, crisp label.
  - **Condensed Rail (`56px`):** Centered `18×18px` vector `FluentIcon` + sleek floating hover tooltip bubble on mouse-over; auto-condenses when `root.width < 900px` (while allowing manual override).
- **Bottom Pinned Group (below `SettingsDivider`):**
  1. **`Launch Widget` / `Close Widget`** pinned directly **above `About`** — uses a crisp power/dock `FluentIcon` + live green/muted status dot (in condensed mode: icon + status dot + hover tooltip). Updates instantaneously and stays 100% synchronized via the fixed cross-integrity Mutex/Pipe.
  2. **`About`** pinned at the **very bottom** of the sidebar.
- Window minimum size relaxed cleanly from `980×660` to **`820×600`** so half-screen Windows 11 Snap works smoothly with zero clipping!

---

## 5. Custom HSV + Alpha Color Picker & Theme-Base Color Sync (`ui/color_picker.slint`, `ui/taskbar_customizer.slint`)

Replacing the bulky 7×9 dot grid seen in `image_82ae5a.png`:
1. **`"Sync Widget Colors with Active Theme"` Toggle (Default `ON`):**
   - When ON: switching any built-in or custom theme automatically applies its curated Dark-taskbar and Light-taskbar widget color palettes (`sync_widget_colors_with_theme: bool` in `TaskbarAppearance`).
   - Editing any individual token color automatically flips `sync_widget_colors_with_theme = false` (or user can re-enable anytime to resync).
2. **Compact 2-Column Color Token Grid (1-Column when Narrow):**
   - Clean cards for the 7 widget tokens (`Up Arrow`, `Up Text`, `Down Arrow`, `Down Text`, `Pill Fill`, `Pill Border`, `Glow Color`) plus 3 speed-tier tokens when Color Coding is enabled.
   - Each token displays a crisp checkered-alpha color swatch + token label + hex badge.
3. **Interactive Custom HSV + Alpha Color Picker Popover (`ui/color_picker.slint` + `tiny-skia` SV/Hue/Alpha gradient bitmaps in `src/dashboard/chart_render.rs`):**
   - Clicking any token swatch opens a sleek Fluent 2 `PopupWindow` containing:
     - **2D Saturation × Value gradient square** (`TouchArea` drag + crosshair thumb, rasterized crisply for current Hue)
     - **Horizontal Hue spectrum slider** (`0°–360°` rainbow strip + thumb)
     - **Horizontal Alpha opacity slider** (checkerboard -> color gradient + `%` readout)
     - **Live Hex (`#RRGGBBAA`) input** + 6 harmonious quick swatches from the active theme
     - Instant live preview + IPC sync to the taskbar widget as you drag!
4. **Responsive ScrollView & Thin Windows 11 Scrollbars:**
   - Every `ScrollView` root `VerticalLayout` sets `width: scroll.visible-width` so `Appearance Preview`, `Glow Intensity`, `Border Width`, sliders, and dropdowns NEVER clip horizontally (`image_82ae5a.png` eliminated!).
   - Clean custom thin scroll wrapper / consistent right padding across all scrollable views.
