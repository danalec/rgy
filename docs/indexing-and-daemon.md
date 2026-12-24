# Indexing and the `searchd` Daemon

This guide covers how `rgy` builds and maintains its name index, how `searchctl`
and `searchd` differ, how to inspect daemon state and logs, and how to run a
scheduled refresh instead of a resident daemon.

See [MANUAL.md](../MANUAL.md#3-daemon-vs-scheduled-refresh) for the concise
command reference and wire protocol details.

## `rgy` / `searchctl` and `searchd` are NOT systemd services

Neither `rgy` (`searchctl`) nor `searchd` is part of systemd, and neither
requires systemd or root privileges. Despite the `*ctl`/`*d` naming:

- **`rgy` (`searchctl`)** is an ordinary CLI program: it walks or reuses a local
  snapshot cache in `~/.cache/rgy/` and exits immediately.
- **`searchd`** is an *optional*, offline, per-user filename cache (~20–30 MB
  RAM) so `rgxy` answers in `< 2 ms` instead of re-walking disk. On Linux it
  prunes heavy build/VCS/cache folders (`.git`, `node_modules`, `target`,
  `.cache`) and foreign/virtual/FUSE/network mounts, caps its `inotify` budget
  at 25% of `fs.inotify.max_user_watches` so IDEs never hit `ENOSPC`, and its
  shipped user unit enforces `Nice=15`, `IOSchedulingClass=idle`,
  `NoNewPrivileges=yes`, `UMask=0077`, and `RestrictAddressFamilies=AF_UNIX`
  (blocking TCP/UDP in the kernel).
- **Zero-RAM on-demand mode**: run `rgy-autostart install --on-demand` (or
  `systemctl --user enable --now rgy-searchd.socket`) so `searchd` uses **0 MB
  at boot**, wakes on the first query, and hibernates cleanly after
  `--idle-timeout 15m`.

`rgy-autostart` writes whatever login form your machine already runs:

- **Linux**: systemd user unit or socket (`--on-demand`), **dinit** user service
  (`~/.config/dinit.d/`), OpenRC, runit, SysV, or XDG desktop autostart.
- **Windows**: a Task Scheduler logon task or an `HKCU` run value.
- **macOS**: a launchd agent.
- **FreeBSD**: an `rc.d` service in `/usr/local/etc/rc.d` (or the desktop
  session's entry when not running as root).

Nothing in `rgy` depends on systemd — you can use `rgy` in CLI-only mode
(`install.sh --mode cli`), on-demand mode (`install.sh --mode on-demand`), or
with no init system at all.

## Daemon vs. one-shot + schedule

`searchctl` reads a name index it keeps in the platform cache folder, keyed by
the tree you point `--root` at. There are **two ways to keep that index fresh**
— pick one, because both write the same file:

| | daemon | one-shot + schedule |
|---|---|---|
| Process | resident `searchd`, started at login | none; one `searchctl` run at a time |
| Freshness | live change feed (`inotify` / USN journal / FSEvents): changes land as they happen | a snapshot, rebuilt whenever you run the command |
| Queries | always warm | reuse the snapshot for 30 minutes (`--max-age`), then rebuild on demand |
| Setup | `rgy-autostart install`; after the fact, `install.sh --activate` / `install.ps1 -Activate` | `searchctl --root ~ --reindex --count '*'`, then schedule it |

## Rebuilding the index manually

Recreate the index and pick up new, changed, and deleted files in one command —
`rgy`'s equivalent of `updatedb`:

```sh
searchctl --root ~ --reindex --count '*'
```

- `--reindex` forces a full walk even when a usable snapshot exists.
- `'*'` is a whole-path glob matching every entry (a query is required).
- `--count` prints one number instead of every hit.

A later plain query reuses that snapshot for 30 minutes; `--max-age 0` means
*never reuse*, so every query rebuilds it.

## What package-manager installs require

The one-line installer activates the daemon for you. A package manager (Scoop,
AUR, an extracted archive, crates.io) does **not**, and its post-install message
offers the same setup commands:

- **`searchctl` needs an index, not a daemon.** It builds one on the first
  query (or on the one-shot command above) and answers without any service.
  Rebuilding it at least once is what makes searches fast; the result can be
  up to 30 minutes stale until the next rebuild.
- **`rgxy` needs a *running* `searchd` for live and content search.** It is a
  client of the daemon over a socket or named pipe (falling back to a local
  cached index of your home directory for name searches when no `--endpoint` is
  passed). Content queries (`grep:`) always require `searchd`.

To install and configure the daemon, run `rgy-autostart install` (or
`install.sh --activate` / `install.ps1 -Activate` after the fact). Run
`rgy-autostart doctor` to inspect what is registered and whether it is up.

**Windows logon task detail:** `rgy-autostart install` starts the daemon
immediately on Linux (`systemctl --user enable --now`) and macOS
(`launchctl bootstrap`), but on Windows it registers a **logon** task — the
daemon starts at your *next* login, not in the current session. The Windows
installer (`install.ps1` and `install.ps1 -Activate`) runs
`schtasks /Run /TN rgy-searchd` right after registering so the daemon starts
immediately too. If you register by hand on Windows, `rgy-autostart doctor`
prints that same `fix:` command.

## Watching the index build and checking daemon state

While `searchd` starts, it prints `walking the tree`,
`scanning… <dirs> dirs, <entries> entries` every 500 ms, and then
`indexed N entries → <path>` to stderr.

Once it is up:

- `rgy-autostart doctor` tells you whether it is registered and running.
- Sending `{"op":"status"}` to its socket returns:
  `{"op":"status","docs":N,"event_id":…,"catch_up":"relisted","tv":false,"feed":"live"}`
  - `docs` is the live entry count.
  - `catch_up` says whether it replayed a change journal or walked the tree again.
  - `feed` says whether the tree is still being followed (`live` / `gone` / `none`).

See [MANUAL.md](../MANUAL.md#diagnostics--logs) for exact commands and every
field.

## Trying `rgxy` without installing anything

Start a daemon in the foreground — no systemd, no login entry, nothing
registered — and point the launcher at it. Stop it with `Ctrl+C` when done:

```sh
# Linux, macOS, FreeBSD
searchd --root ~ --listen uds:/tmp/rgy-try.sock &
rgxy --endpoint uds:/tmp/rgy-try.sock --query invoice
```

```powershell
# Windows
Start-Process searchd.exe -ArgumentList '--root', $env:USERPROFILE, '--listen', 'pipe:rgy-try'
rgxy.exe --endpoint pipe:rgy-try --query invoice
```

Or, for a single question with no daemon at all, run `searchctl` directly:
`searchctl --root ~ "invoice"`.

## Compared with `locate` / `updatedb`

`locate` answers from a static database that `updatedb` rebuilds on a
schedule (traditionally a daily cron job); a file created after the last
`updatedb` is invisible until the next run. `rgy`'s one-shot mode mirrors that
model (`searchctl --reindex` is `updatedb`, a daily timer is the cron job, and
`searchctl <query>` is `locate`). Daemon mode is the other answer — a resident
`updatedb` that applies changes continuously without needing a schedule.

| | `locate` / `updatedb` | `rgy` |
|---|---|---|
| Match | path substring / glob | typo-tolerant fuzzy, plus exact (`'x`, `^x`, `x$`, `=x`), phrase, negation (`!x`), OR (`\|`), and whole-path globs |
| Filters | none | `ext:` `type:` `size:` `dir:` `in:` `mtime:` `re:` `limit:` `sort:` |
| Inside the file | never | `grep:` `regex:` `sym:` with `path:line:text` output |
| Ranking | none | ranked results |
| Privileges | `updatedb` usually needs root to walk the whole disk | per-user, no root: you choose `--root`; the daemon is a login entry (user unit on systemd) |
| Freshness | next scheduled `updatedb` | live (daemon) or on demand (one-shot) |

## Once a day with systemd, without the daemon

On a systemd machine, `rgy-autostart install` writes a **user** unit
`rgy-searchd.service` and arms it with `enable --now` (on OpenRC, runit, or SysV
init it writes that manager's form instead). If you prefer the snapshot model,
write a oneshot service and timer in `~/.config/systemd/user/`:

```ini
# ~/.config/systemd/user/rgy-index.service
[Unit]
Description=Rebuild the rgy name index once
[Service]
Type=oneshot
ExecStart=%h/.local/bin/searchctl --root %h --reindex --count '*'
```

```ini
# ~/.config/systemd/user/rgy-index.timer
[Unit]
Description=Daily rgy index refresh
[Timer]
OnCalendar=daily
Persistent=true
[Install]
WantedBy=timers.target
```

```sh
systemctl --user daemon-reload
systemctl --user enable --now rgy-index.timer
```

`Persistent=true` runs a missed rebuild at the next boot. Use `/usr/bin/searchctl`
in `ExecStart` when a package manager installed the binary there.

**Do not run this timer and the daemon on the same tree:** both write one index
file, and a scheduled `--reindex` would overwrite the daemon's live state. A
timer that runs `searchd --root ~ --index-once` instead may share the tree: it
rebuilds only when no daemon answers. See
[MANUAL.md](../MANUAL.md#scheduled-rebuild-no-resident-daemon).

## Where daemon diagnostics go

On Windows, the task scheduler starts `searchd` in your own session, so it
gives the console back instead of keeping an open terminal window. On Linux and
macOS, the platform's own tools keep the log.

| platform | where the diagnostics go |
|---|---|
| Windows | a file — `--log <file>`, or `<cache>/searchd.log` (`%ProgramData%\rgy\searchd.log` for the service) and `<cache>/searchctl-serve.log` |
| Linux | the journal — `journalctl --user -u rgy-searchd.service -f` |
| macOS | launchd's own log — `launchctl print gui/$(id -u)/com.rgy.searchd` |

Logs are **appended**, never truncated, and flushed as written, so output from
the previous login remains available. See
[MANUAL.md](../MANUAL.md#diagnostics--logs).
