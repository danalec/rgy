# rgxy on X11 (Linux and FreeBSD)

`rgxy` is the floating launcher over the rgy search daemon. On Windows it is a
Win32 overlay drawn with GDI; on **Linux and FreeBSD** it is the same launcher
over an X11 window, drawn in pure Rust. Both desktop kernels speak X11, so one
backend serves both. The window driver itself is **one** driver:
`bins/rgxy/src/gui.rs` is shared, and `bins/rgxy/src/platform.rs` names the
backend — `rgy-launcher-windows` on Windows, `rgy-launcher-x11` on Linux and
FreeBSD. Both export the same `Window`, `Event`, `Key`, `View`, `Hook`, `Combo`,
`Sole` and `actions`, so the model, the daemon client, the settings panel, the
preview, the usage history and the bounded worker pools are identical on every
host with a window.

## The settings panel and the hotkey

The panel is `Ctrl+,` or `>settings` (`Ctrl+S` in the terminal interface). Its
rows come from `rgy_launcher::SETTINGS`, grouped under 9 interactive category
tabs (`General`, `Appearance`, `Vision`, `CAS`, `Search`, `Tabs`, `Shortcuts`,
`Advanced`, `All`, switched via `Tab`/`Shift+Tab` or pointer click; GUI opens
on `General`, and auto-keeps the bar visible on blur while Settings is open).
Pressing `Ctrl+Alt+=` (local, non-global) or `Ctrl+Shift+P` toggles
`overlay.keep_open`; custom tabs also support per-tab `tab.<n>.keep_open`, and
`Settings → CAS` puts the `calc.enabled` switch first alongside `cas.keep_open`,
`cas.font` (searchable system font picker with live preview), and
`cas.font_size`. Pressing `F5` or `r` refreshes `Daemon` and `Index` status in
place (both stay always visible in `Advanced` without enabling destructive
actions; `Enter` on `Index` copies the resolved `.idx` path). Pressing `/` or `Ctrl+F`
filters rows live as you type, `Backspace` resets the highlighted setting to
its default, modified rows carry a `●` marker, the status line explains each
setting, and rows render visual `Toggle`, `Slider` (with default tick), and
colour `Swatch` widgets. Rows cover overlay/TUI/picker themes (including
`"auto"`, `overlay.theme.dark`, and `overlay.theme.light`), **126 languages** via
a searchable picker, width, rows, position, translucency, zoom, hotkey,
double-tap window, adaptive backdrop (`adaptive.backdrop`, `adaptive.strategy`),
colorblind accessibility (`vision.profile`, `vision.surface`, `vision.accent`,
`vision.match`, `vision.aaa`, `vision.cues`), picker arguments, `empty.show`
(`"hint"`, `"recent"`, or `"stars"`), `preview.layout` (`"overlay"` vs
`"split"`), `esc.clear`, `scroll.fast`, restore defaults, and customizable
editing/navigation/star keybindings — where each key row waits for the key that
will bind it. Theme rows carry `(dark)` / `(light)` indicators and accent colour
swatches; `>theme` / `/theme` (with an optional filter, such as `>theme dracula`
or `>theme catppuccin`) opens the searchable live-preview theme switcher, and
`>vision` opens the personal colorblind profile and swatch picker (`↑`/`↓`
preview live, `Enter` saves, `Esc` reverts). Every change is written to
`settings.tsv` and applied at once. **Changing the shortcut does not need a
restart**: the
driver drops the old grab and installs the new one in the same process.
Measured under openbox on FreeBSD 15.1: with `combo ctrl+space` armed, one
Right on the hotkey row rewrote the file to `double alt 400`; the old
Ctrl+Space then stopped toggling the hidden window and a double tap of Alt
showed it again.

## Running it

A bare `rgxy` is the resident launcher. It needs an **X11 display**:

- a classical X11 session sets `DISPLAY`;
- a Wayland session reaches it through **XWayland**, which sets `DISPLAY` too;
- a Wayland-only session (no XWayland) has no X server to connect to, and the
  launcher falls back to the terminal interface, saying why.

There is no per-user display setup: `rgxy` opens its own display connection,
checks it in `session_available()`, and takes one claim per session before it
builds anything. To install the application-menu entry and icon (and register
the `.tabfilter`, `.tabpack` and `rgxy://` file associations in the user
profile), run `rgxy --register-file-assoc` once.

```sh
rgxy --register-file-assoc  # menu entry + icon + MIME associations
rgxy                 # resident launcher, hidden until Alt+Space or the tray icon
rgxy --show          # open it immediately
rgxy --theme nord    # per-session theme override without altering settings.tsv
rgxy --theme auto    # follow OS light/dark mode for this session
rgxy --no-hook       # run without the global hotkey
rgxy --tui           # the terminal interface, over the same source
rgxy --query report  # one search, printed, and out
rgxy                 # then type >settings for settings, >theme to pick a theme, or = 2 + 2
```

## What it is made of

| | |
|---|---|
| window | an override-redirect X11 popup; the frame is computed in client memory and handed over with one `XPutImage` |
| pixels | a `u32`-per-pixel surface computed by the crate: integer source-over blending, antialiased rounded corners, a vertical gradient and a soft inner shadow |
| text | **FreeType**, `dlopen`ed, with the glyph fields read through guarded LP64 offsets; the built-in 8x8 bitmap font is the fallback when the library or the font file is missing |
| icons | customizable icon system (`icons.style`, `icons.color`, drop-in `.png`/`.ico` files & custom packs in `icons/`): defaults to freedesktop **theme icons** decoded in `no_std` Rust (8-bit PNG and PNG/DIB32 ICO), plus built-in `minimal`, `classic`, `rounded`, `mono`, `text`, and `hidden` styles for both search rows and CAS Load/Save buttons |
| rows | a selection pill with an accent bar, one icon per kind, the matched characters picked out in the match colour, and a scrollbar when the answer is longer than the panel |
| tray | a freedesktop **XEmbed** system-tray icon (`_NET_SYSTEM_TRAY_S0`) with a five-row menu: the dimmed title **rgy** (not a command), then Search, Settings, Edit settings.json, Quit |
| hotkey | **Alt+Space** by default — a passive `XGrabKey` on the root window (`Mod1Mask` + `XK_space`). The settings panel can change it to a double tap of Control/Alt/Shift or to another registered combo; the file spells it `combo alt+space`, `double ctrl 400`, and so on. |
| one instance | Linux: an **abstract** Unix socket named with the uid and a hash of `DISPLAY`. FreeBSD has no abstract sockets, so a filesystem socket in `/tmp` is used instead, with a connect-first probe and `unlink` of a stale file. A second `rgxy` asks the first to show itself and leaves. |
| actions | `xdg-open` for a result, `$VISUAL`/`$EDITOR` detached (`>edit`, `Ctrl+E` when unbound, or `Alt+Enter`), the containing folder for *reveal*, and the X `CLIPBOARD` selection for copy, `>copy-content`, and paste |

## Productivity, preview, and navigation

- **Offline CAS, drafts, syntax palettes & custom icons**: multi-line
  reactive CAS (`diff`, `integrate`, `solve`, `ode`, linear algebra,
  126-language natural units) renders a two-column sheet with clickable Load &
  Save header icon buttons (`/cas-load`, `/cas-save`), independent CAS theme
  (`/cas-theme`, including `opal` and `notebook`), 12 code-editor syntax
  palettes (`/cas-syntax`), portable `.cas-theme` skin containers
  (`/cas-skin`, `/cas-skin-export`), and customizable row/CAS icons (`/icons`,
  `icons.style`, `icons.color`, drop-in `.png`/`.ico` files, and custom packs).
  See [cas-and-customization.md](cas-and-customization.md).
- **Split-pane, highlighted & adapter previews**: `Ctrl+P` toggles overlay
  preview and `Alt+P` / `>split` (or `preview.layout`: `"split"` vs `"overlay"`)
  toggles side-by-side live preview tracking selection, using
  `rgy_launcher::highlight::highlight_line` for syntax/match highlighting and
  `rgy_adapters` for `pdf`, `docx`, `xlsx`, `xlsm`, `pptx`, `odt`, `ods`, `odp`,
  `epub`, and `zip`.
- **Search mode cycling**: `Alt+M` / `>mode` cycles `Names` → `grep:` →
  `sem:` → `hybrid:` → `Names` with `[GREP]`, `[SEM]`, `[HYBRID]` header pills.
- **Multi-select & batch actions**: `Ctrl+Space` or `Shift+Up`/`Shift+Down`
  toggles row marks; `Ctrl+C` copies newline-joined marked paths, `Ctrl+D`
  batch-toggles stars, and `Esc` clears marks first.
- **Quick directory browsing & tabs**: `Tab` enters a folder, `Backspace` at a
  trailing slash pops the parent, `~/` expands `$HOME`, and `>save-tab` saves
  the active query/filters as a persistent tab.
- **Empty bar mode (`empty.show`)**: shows `"hint"`, `"recent"`, or `"stars"`
  before typing (`settings.json` / settings panel).

## Themes

`rgxy` ships **39 built-in WCAG-AA themes** across dark and light
palettes: `warm`, `midnight`, `dark-cool`, `light`, `high-contrast`, `nord`,
`dracula`, `gruvbox`, `solarized`, `tokyo-night`, `everforest`, `catppuccin`,
`solarized-light`, `catppuccin-macchiato`, `catppuccin-frappe`,
`catppuccin-latte`, `tokyo-night-storm`, `tokyo-night-day`, `gruvbox-light`,
`everforest-light`, `rose-pine`, `rose-pine-moon`, `rose-pine-dawn`, `kanagawa`,
`one-dark`, `one-light`, `monokai`, `github-dark`, `github-light`, `ayu-dark`,
`ayu-mirage`, `synthwave`, `oled`, `high-contrast-light`, `evangelion`,
`evangelion-modern`, `evangelion-mono`, `opal`, and `notebook`.

- **Interactive switcher**: `>theme` or `/theme` (optionally filtered, e.g.
  `>theme dracula` or `>theme catppuccin`) lists matching themes with accent
  swatches; `↑`/`↓` re-renders the window live, `Enter` writes the selection to
  `settings.tsv`, and `Esc` reverts to the previous theme.
- **Session override & adaptive `"auto"`**: `rgxy --theme <name>` overrides the
  overlay theme for that session without altering `settings.tsv`. Setting
  `overlay.theme`, `tui.theme`, or `fzf.theme` to `"auto"` (or `--theme auto`)
  follows OS light/dark mode using `overlay.theme.dark` and
  `overlay.theme.light` (or `RGY_THEME_MODE=light|dark`).
- **Custom WCAG-AA JSON themes**: user themes in `~/.config/rgy/themes/*.json`
  (Windows: `%APPDATA%\rgy\themes\*.json`; override: `RGY_THEMES_DIR`) are
  validated for all 8 colour roles and WCAG-AA legibility and loaded into the
  built-in palette list.
- **Light and dark rendering**: the window renderer uses theme-aware preview
  backdrops, surface highlights, and accent swatches across light and dark
  themes, and the settings panel displays `(dark)`/`(light)` indicators beside
  each theme.

## Adaptive backdrop & colorblind accessibility

- **Adaptive backdrop sensing (`>adapt`)**: right before showing the X11
  window, `rgy-launcher-x11` calls `sample_root_region` (`XGetImage` guarded by
  a silent `XSetErrorHandler` in `crates/launcher-x11/src/x.rs`) behind the
  target bar geometry and emits `Event::Backdrop(Vec<Rgb>)`. The `#![no_std]`
  analyzer (`rgy_launcher::backdrop::analyze`) computes median luminance with
  `138`/`118` hysteresis, dominant chromatic hue/saturation, and visual variance
  (suggesting higher translucency opacity over busy backgrounds). Depending on
  `adaptive.backdrop` (`off`, `suggest` one-click banner, or `auto` chameleon
  palette) and `adaptive.strategy` (`harmony` or `contrast`), the window
  suggests or applies an adapted palette without flicker.
- **Colorblind accessibility & personal swatches (`>vision`)**: `vision.profile`
  offers Viénot/Brettel simulation presets (`protanopia`, `deuteranopia`,
  `tritanopia`, `achromatopsia`) or a `custom` personal mode where you choose
  a high-legibility `vision.surface` (`deep-dark`, `slate`, `soft-light`,
  `high-contrast`) and the two accent/match colours you distinguish best
  (`vision.accent`, `vision.match` from 12 curated high-visibility swatches).
  `vision.aaa` enforces WCAG AAA (`7:1`) contrast across both `background` and
  `selected` plus CVD separation checks, while `vision.cues` enables non-color
  cues on X11: a 4px selection bar, pixel underlines under matched characters,
  and an outer focus outline.

The crate is `no_std` + `alloc`. All Xlib and libc calls are declared by hand in
`crates/launcher-x11/src/x.rs`; there is no X11 binding crate, no `windows`
crate, no `libc` crate and no GUI toolkit. Xlib is resolved at **runtime** with
`dlopen("libX11.so.6")` + `dlsym`, so no target — glibc, musl, aarch64, FreeBSD —
needs a `libX11.so` development symlink at build time. If the library is absent
at runtime, every wrapper answers zero and the launcher takes the terminal
interface. That is the same graceful answer the tree gives a machine with no
desktop on Windows.

## The two kernels

The differences are confined to `x.rs` and `sole.rs`, behind `#[cfg]` on the
OS; nothing else in the crate knows which kernel it is on. They were taken
from FreeBSD's own headers (`sys/sys/un.h`, `sys/sys/socket.h`,
`sys/sys/fcntl.h`, `include/unistd.h`, `sys/sys/signal.h`):

| | Linux | FreeBSD |
|---|---|---|
| `O_NONBLOCK` | `0o4000` | `0x0004` |
| `O_CLOEXEC` | `0o2000000` | `0x0010_0000` |
| `SOCK_CLOEXEC` | `0o2000000` | `0x1000_0000` |
| `SOCK_NONBLOCK` | `0o4000` | `0x2000_0000` |
| `SIGCHLD` | 17 | 20 |
| `sockaddr_un` | `{u16 family, [u8;108]}` = 110 bytes | `{u8 len, u8 family, [u8;104]}` = 106 bytes |
| abstract sockets | yes | no |

`pipe2` takes `O_*` flags on both kernels while `socket()`/`accept4()` take
`SOCK_*` flags — on Linux the close-on-exec values happen to coincide, on
FreeBSD they do not, so the seam keeps both names. `pipe2`, `accept4`,
`unlink`, `getuid`, `fork`, `setsid`, `execvp` and the `dl*` functions all
exist in FreeBSD's libc; `RTLD_LAZY` is 1 on both.

## What a reader should know

- **The tray needs a host.** On X11, the freedesktop XEmbed tray selection
  must have an owner (a panel or a tray applet). On Wayland (and when no XEmbed
  owner exists on X11), `Tray` uses StatusNotifierItem over the D-Bus session
  bus. If neither is available, the icon is refused, the launcher still runs on
  the hotkey, and the reason is kept in the line under the field.
**Alt+Space is the default on every desktop, but a window manager may
already own it.** `openbox`, GNOME, KDE and COSMIC bind Alt+Space to the
window menu; a passive `XGrabKey` of a key another client grabbed fails
with `BadAccess`. The launcher says so in the line under the field and
keeps running — the tray icon still opens it. On such a desktop put a
different shortcut in `settings.tsv`, for example:

```sh
hotkey	combo ctrl+space
```

or, for a double tap:

```sh
hotkey	double ctrl 400
```

There is one `hotkey` key in the file and the last line wins, so the two
shapes are alternatives — not two lines to put in the file.

On a bare X server (or one whose WM does not take Alt+Space) the default
works while the window is hidden: measured on FreeBSD 15.1, Escape hid
the window and Alt+Space showed it again.

- **The hotkey is a passive grab.** Alt+Space is a registered combo, so it is
  one gesture rather than two taps and it works while the window is hidden.
  Grabbed keys are replayed with `XAllowEvents(ReplayKeyboard)` so the user's
  own Alt+Space still reaches the window manager;
  another program that grabbed the same key can still win the grab.
- **The font is ASCII plus derived Latin-1.** Printable ASCII has real 8x8
  glyphs; accented letters (`ã`, `ç`, `é`, …) are the base letter with an
  accent row, and anything else is spelled `?`.
- **Reveal opens the folder.** X11 has no Explorer `/select,` equivalent; the
  containing folder is opened instead. `xdg-open` comes from `xdg-utils`
  (a port/package on FreeBSD); if it is not installed the refusal is said on
  the line under the field.
- **A resident launch from a terminal keeps that terminal.** Windows gives
  its own console back with `FreeConsole`; an X11 session has no console
  window to close, and `rgxy` does not daemonize itself. Start it from a
  desktop entry, a login item or a compositor autostart (or with `&`).
- **A missing `libX11.so.6` is not a build failure**, because Xlib is loaded
  at runtime. It is a machine without an X server, and that machine gets the
  terminal interface.

## Wayland sessions

When `WAYLAND_DISPLAY` is set, `rgxy` now connects **natively** over the
Wayland Unix socket (no `libwayland-client` link dependency; zero XWayland
overhead) and falls back to X11/XWayland only if the compositor lacks the
required globals. Override with `RGY_BACKEND=wayland`, `RGY_BACKEND=x11`, or
`RGY_BACKEND=auto` (default).

- **Native window & protocols.** Uses `zwlr_layer_shell_v1` (overlay layer,
  exclusive keyboard interactivity, floating above panels with
  `exclusive_zone = -1`) on COSMIC, Sway, Hyprland, Niri, Labwc, and River,
  with an `xdg_wm_base` fallback for compositors without layer-shell. Renders
  through the same pure-Rust `Surface` into `wl_shm` `ARGB8888` buffers
  (`memfd_create` on Linux, `shm_open` on FreeBSD) with premultiplied alpha
  for real transparent rounded corners, `zxdg_output_manager_v1` +
  `wl_surface::EV_ENTER` for multi-monitor logical geometry,
  `wp_fractional_scale_manager_v1` + `wp_viewporter` for crisp fractional DPI
  scaling, `wp_cursor_shape_manager_v1` for pointer shapes, top grip-bar drag
  and left/right edge resize, runtime `dlopen("libxkbcommon.so.0")` for full
  keymap and modifier translation (plus key repeat), and
  `wl_data_device_manager` for clipboard ownership and `text/uri-list`
  drag-and-drop (falling back to `wl-copy` if no seat serial has arrived yet).
  Paste reads via `wl-paste --no-newline` when present.
- **Native StatusNotifierItem tray.** On Wayland (and as a fallback on X11 when
  no `_NET_SYSTEM_TRAY_S<n>` owner exists), `Tray` speaks
  `org.kde.StatusNotifierItem` and `com.canonical.dbusmenu` directly over the
  D-Bus session bus Unix socket (`dbus.rs` / `sni.rs`, zero external crates).
  Left-click emits `Event::Show`; the menu provides `Search`, `Settings`,
  `Edit settings.json`, and `Quit`.
- **The hotkey goes through the portal (or COSMIC config).** An X11 grab cannot
  take keys the compositor owns, so on Wayland sessions without a COSMIC
  binding the toggle is registered with
  `org.freedesktop.portal.GlobalShortcuts` (via the session's `gdbus` CLI).
  When the portal is not there — no `gdbus`, no portal, or a refused bind —
  the reason is said on the line under the field and on stderr, and every
  reason names the way out: bind a key to `rgxy --toggle` in the compositor's
  own keyboard settings. When `rgxy --toggle` is already bound in COSMIC's
  user shortcuts map, the portal monitor is skipped so the launcher neither
  double-toggles nor emits a portal warning.
- **COSMIC has no GlobalShortcuts portal**, but it reads user shortcuts from
  `~/.config/cosmic/com.system76.CosmicSettings.Shortcuts/v1/custom`.
  `rgxy --register-shortcut [combo]` adds a `Spawn("<exe> --toggle")` entry
  there (default combo `super+shift+space`; COSMIC's `super+space` belongs to
  the input-source switch). Existing custom shortcuts are preserved, a combo
  already bound in custom or defaults is refused instead of clobbered, and
  re-registering replaces the previous rgxy entry. The compositor watches the
  config directory, so the binding takes effect without a restart.
  `rgxy --unregister-shortcut` removes only the rgxy toggle entry:

```sh
rgxy --register-shortcut                  # Super+Shift+Space
rgxy --register-shortcut alt+space        # or an explicit combo
rgxy --unregister-shortcut                # remove it
```

  On Linux and FreeBSD, `install.sh` (a normal install and `--activate`)
  detects COSMIC and registers `alt+space` automatically through
  `rgxy --register-shortcut alt+space`; `--no-shortcut` leaves the
  compositor's shortcuts alone, and `--uninstall` removes the rgxy entry.
  A combo already bound to another action is reported and left untouched.
- **`rgxy --doctor` reports the session.** The `wayland` row reports whether
  the session is Wayland, whether COSMIC's shortcut is already bound (or
  whether `gdbus` is on `PATH`), and whether `wl-copy`/`wl-paste` are present.
- **Live COSMIC verification.** Tested on bare-metal CachyOS (`cosmic-comp`
  with AMD Radeon 780M):
  - Native Wayland (`DISPLAY` unset, `RGY_BACKEND=wayland`): zero `libX11.so.6`,
    `libEGL`, or `libGL` loaded at rest; only `libfreetype.so.6`,
    `libxkbcommon.so.0`, and `/memfd:rgy-wayland-shm`. Multi-monitor logical
    sizes use `zxdg_output_manager_v1` / `zxdg_output_v1` plus
    `wl_surface::EV_ENTER` (independent of `wl_output` `EV_MODE`/`EV_SCALE`
    order), edge resize anchors left-edge drags and reports real `across`, top
    grip-bar drag moves the overlay anchor live, and clipboard writes fall back
    to `wl-copy` when no seat serial has been seen yet.
  - SNI tray registered on `org.kde.StatusNotifierWatcher` answering
    `Properties.Get Id` (`'rgxy'`), `ToolTip` ARGB32 pixmaps, and
    `com.canonical.dbusmenu.GetLayout` (5 rows), and DBusMenu item `5` (`Quit`)
    exited and unregistered cleanly.
  - `--toggle` cycled hide/show/hide/show cleanly after fixing
    `sole::accept_request` to ignore empty connect-and-close liveness probes
    from `Sole::take` (which previously decoded as `Show` immediately before
    `Toggle`), and `Ctrl+V` pasted text via `wl-paste --no-newline` with live
    `searchd` queries.
  - Optional GPU plotting (`calc.plot_gpu = true`, off by default) falls back
    from `EGL_DEFAULT_DISPLAY` to `eglQueryDevicesEXT` +
    `EGL_PLATFORM_DEVICE_EXT` so Mesa discovers `AMD Radeon 780M Graphics
    (radeonsi, phoenix, ACO)`, and paints full border corners under OpenGL's
    diamond-exit rule; live Evangelion `plot(sin(x), cos(x))` (`228 µs`) and
    `plot3d(sin(x)*cos(y))` (`1.1 ms`) both rendered with the `GPU` badge.
    (Enabling `calc.plot_gpu = true` loads `libEGL_mesa.so.0` and
    `libdrm_amdgpu.so.1` on demand.)

## Verification

The X11 bodies are behind
`#[cfg(any(target_os = "linux", target_os = "freebsd"))]`; the pure decisions
(vocabulary, keysym decoder, geometry, icon pixels, protocol numbers) are
un-gated and tested on every host.

```sh
cargo check -p rgy-launcher-x11 -p rgxy --target x86_64-unknown-linux-gnu
cargo clippy -p rgy-launcher-x11 -p rgxy --target x86_64-unknown-linux-gnu --all-targets -- -D warnings
cargo check -p rgy-launcher-x11 -p rgxy --target x86_64-unknown-freebsd
cargo clippy -p rgy-launcher-x11 -p rgxy --target x86_64-unknown-freebsd --all-targets -- -D warnings
cargo check -p rgy-launcher-x11 -p rgxy --target x86_64-unknown-linux-musl
cargo check -p rgy-launcher-x11 -p rgxy --target aarch64-unknown-linux-gnu
cargo fmt --all -- --check
```

The bare-metal `no_std` gate in `.github/workflows/ci.yml` names
`-p rgy-launcher-x11` with the rest of the library tree; the `freebsd-check`
and `freebsd-suite` jobs build and run the whole workspace on FreeBSD. All 69
Xlib symbol names in `x.rs`'s `SYMBOLS` table were checked against
`nm -D --defined-only libX11.so.6` on an Ubuntu glibc 2.43 host (including
`XGetImage`, `XSetErrorHandler`, and the
ones that are macros in `Xlib.h`: `XDefaultScreen`, `XDefaultRootWindow`,
`XRootWindow`, `XConnectionNumber`, `XDisplayWidth`, `XDisplayHeight`, which
libX11 does export as functions), and `dlopen`/`dlsym` are in libc there.

**Honest limit:** this port was compiled, linted and cross-checked for
x86_64-gnu, x86_64-musl, aarch64-gnu and x86_64-freebsd, and the Windows
host's full suite passes, but a live X server session was not available while
it was written — the CachyOS box on the LAN was unreachable. A hand test at a
real X11 desktop on **both** Linux and FreeBSD (open the window, click the tray
icon, paste, press the hotkey, start a second `rgxy`) is still needed before
calling the systray, the FreeBSD filesystem socket and the passive-grab hotkey
verified at runtime. The FreeBSD CI VM runs the suite but has no display.
