# The post-install choice (reference for package maintainers)

This is the canonical shape of the post-install question for package-manager
installs of rgy. Scoop (`bucket/rgy.json` in `danalec/scoop-alts`) and the
three AUR packages (`rgy-search-bin`, `rgy-search-avx2-bin`,
`rgy-search-znver4-bin`) carry a copy of it in their own repositories. The
working copies in *this* tree are the reference; keep the copies in step when
the choice changes.

## What the choice must say

1. **`searchctl` is not a systemd service and does not require systemd.** It is
   a plain CLI. The `searchd` daemon is a separate, optional binary.
2. **Ask the user** whether to install and configure the daemon right there.
   A package install never registers a login item silently.
3. **`searchctl` needs an index, not a daemon.** Index at least once:
   `searchctl --root ~ --reindex --count '*'`.
4. **`rgxy` needs a *running* `searchd`, not an index.** Indexing once does not
   make it work; with no daemon it says `no connection to the daemon`.
5. **Give a daemon-free way to try `rgxy`:** start `searchd` in the foreground
   on a temporary endpoint and point `rgxy` at it, with nothing registered.
6. **Never run the daemon and a scheduled rebuild on the same tree** — both
   write the same index file.

## The Windows distinction that matters

`rgy-autostart install` does **not** start the daemon in the current session
on Windows. It creates a Task Scheduler task with an `ONLOGON` trigger (or an
`HKCU\...\Run` value as the weaker fallback), so the daemon starts at the
*next* logon. On Linux (`systemctl --user enable --now`) and macOS
(`launchctl bootstrap`) it does start at once.

So on Windows there are genuinely four answers, and they are all useful:

| choice | what it does |
|---|---|
| `[1]` register for the next logon only | `rgy-autostart install` |
| `[2]` register **and start now** | `rgy-autostart install`, then `schtasks /Run /TN rgy-searchd` (the exact `fix:` line `rgy-autostart doctor` prints) |
| `[3]` the **service**, through the installer | the release's `rgy-<version>-x86_64.msi`, run by `msiexec` with the administrator's consent once; `INSTALLFOLDER=` puts it in a folder of the user's choosing |
| `[N]` do nothing | explain the index-vs-daemon rules above |

`[3]` exists since the MSI carries the service (0.1.10.5). The daemon is then
a Windows service that runs before sign-in and is not stopped by a
sign-out, and it has what a login daemon is refused — the change journal
and the MFT. It is the one answer that elevates, and it says so.

`install.ps1 -Activate` and the end of a normal `install.ps1` install do
option `[2]` automatically. Scoop's `post_install` offers all of them, and
a non-interactive Scoop install does nothing: `RGY_INSTALLER=msi` (with
`RGY_INSTALL_DIR` for the folder) selects `[3]` for a scripted install.

## Rules for the Scoop implementation

The tree's `rgy-autostart` is the **only** thing that should write the login
entry. In particular:

- **Do not add a second `reg add` to `HKCU\...\Run` after calling
  `rgy-autostart install`.** `install` already wrote either a Task Scheduler
  task or an HKCU Run value. A second, hand-written value is a duplicate
  registration with a possibly different command line, and nothing removes it
  on `rgy-autostart uninstall`. If the concern is that a Scoop upgrade moves
  the binaries, register through Scoop's stable `current` symlink instead:
  pass `--binary "$dir\..\current\searchd.exe"` (or the equivalent stable
  path) to `rgy-autostart install --binary <path>`, once, and let the tool
  own the entry.
- **Do not reconstruct the pipe name by hand.** `rgy-autostart` derives it
  from the user name with the protocol's own sanitizer
  (`rgy_proto::endpoint::pipe_name`). A hand-built `pipe:rgy-searchd-<USER>`
  can disagree with the client, and then `rgxy` cannot connect.
- **Do not `Start-Process searchd.exe` on the registered pipe after
  `install`.** Use `schtasks /Run /TN rgy-searchd` (the task that `install`
  just created, carrying the exact registered command line). Running the task
  is idempotent with respect to registration; starting a second `searchd` by
  hand on the same pipe can fail to bind or race the real one.
- Use `rgy-autostart doctor` to check progress: on its first start the daemon
  rebuilds the index of the home directory before it opens its pipe, so
  `rgxy` can keep saying `no connection to the daemon` for a while.
- `rgy-autostart install --launcher` is optional; the resident launcher
  window is Windows-only. The one-line installer passes it when `rgxy.exe` is
  present. Scoop may pass it too, but it must not claim a launcher entry on
  other platforms.
- Guard any `Read-Host` prompt with `[Environment]::UserInteractive` so that
  scripted/CI installs do not hang; default to "do nothing" when it is false.
- **Default to "do nothing", full stop.** A non-interactive install registers
  nothing, and an interactive one that gets no answer in ten seconds
  registers nothing either: a package install never registers a login item
  silently, whoever is at the keyboard.
- **Do not give a build its own pipe name.** `rgxy`, `rgy` and `searchctl` ask
  for the user's pipe (`rgy-searchd-<user>`). A variant that registers its
  daemon on `rgy-searchd-<variant>-<user>` has a daemon its own launcher
  never asks for. There is one daemon per user; whichever build registered
  it is the one that serves.
- **The service is the installer's.** Do not create it by hand (`sc create`,
  a copied service command line): the package's `ServiceInstall` is what
  registers, starts, recovers and removes it. `[3]` runs `msiexec` and
  verifies the installer's digest against the `.sha256` the release
  publishes beside it.
- **Answer the installer's own two questions.** The MSI asks whether there is
  a service at all (`STARTDAEMON`) and whose files it serves (`RGY_USER`),
  and its defaults are the installer's answers: the account the *elevated*
  installer runs as, and a remembered "the files only" from an earlier
  install. A passive install shows no dialog to correct either, so the hook
  answers both itself — `STARTDAEMON=1` (the service was asked for) and
  `RGY_USER=$env:USERNAME` (the account that installed the package, the one
  whose own `rgxy` the pipe admits) — and then asks the machine whether the
  service is really there, instead of taking the installer's exit code for
  the service's existence.
- **Take the entry out when the package goes.** An `uninstaller` hook runs
  `rgy-autostart uninstall --name rgy-searchd` while the tool is still
  there — the daemon's entry alone, since a launcher's entry beside it may
  be the installer's. Without it, `scoop uninstall` leaves a login entry
  pointing at a folder that is gone.

## The corrected Scoop choice, in full

The four answers are kept. The registration is done **once** by
`rgy-autostart install`, the "start now" answer runs the task it just
created, and the service is the installer's. Nothing writes a second
registry value, nothing reconstructs the pipe name, nothing starts a
second `searchd` by hand, and nothing is registered unless somebody
answered — an interactive install that hears nothing in ten seconds
does nothing, and a non-interactive one does not ask.

The four rgy manifests (`rgy`, `rgy-avx2`, `rgy-znver4`, `rgy-git`)
carry this script as their `post_install`, line for line, and the
`uninstaller` below it. They are the same script on purpose: the
variants no longer give themselves a daemon of their own.

```powershell
# The post-install choice for rgy on Scoop. The reference is
# docs/post-install-choice.md in the rgy tree; keep the two in step.
info 'rgy: READ THIS. Despite the name, searchctl is NOT a systemd service and does not require systemd.'
info '  It is a plain CLI. The searchd daemon is a separate, OPTIONAL binary.'
info '  rgxy (the launcher) answers without the daemon too: it falls back to its own name index of your home folder.'
$choice = 'N'
# The installer carries the service from 0.1.10.5 on. An older MSI is the
# per-user package, which does not, and is not offered.
$hasMsi = $false
try { $hasMsi = [version]$version -ge [version]'0.1.10.5' } catch {}
# What a script asked for is answered, whatever the release can do.
$wanted = $env:RGY_INSTALLER -eq 'msi'
# The rgy service is the daemon already: a login daemon beside it would
# only find it on the pipe and leave, at every logon.
$service = Get-Service rgy-searchd -ErrorAction SilentlyContinue
if ($wanted -and $hasMsi -and -not $service) { $choice = '3' }
if ([Environment]::UserInteractive -and $choice -ne '3') {
    info ''
    info '  How do you want the search daemon enabled?'
    info '    [1] Register it for the NEXT LOGON only (do not start it now).'
    info '    [2] Register it AND start it NOW in this session.'
    if ($hasMsi) {
        info '    [3] Install the SERVICE with the Windows installer (MSI): searchd runs before you'
        info '        sign in, in a folder of your choosing. Needs administrator rights (one UAC prompt).'
    }
    info '    [N] Do nothing (default).'
    info '  On its first start the daemon indexes your home directory before it opens its pipe;'
    info '  rgxy connects when that finishes.'
    $keys = if ($hasMsi) { '[123Nn]' } else { '[12Nn]' }
    $menu = if ($hasMsi) { '1, 2, 3 or N' } else { '1 or 2' }
    $prompt = if ($hasMsi) { '  Choose [1/2/3/N] (Enter or N = N): ' } else { '  Choose [1/2/N] (Enter or N = N): ' }
    info "  Press $menu, or N - no answer within 10 seconds keeps the default [N]."
    Write-Host -NoNewline $prompt
    $deadline = (Get-Date).AddSeconds(10)
    try {
        while ((Get-Date) -lt $deadline) {
            if ([Console]::KeyAvailable) {
                $key = [Console]::ReadKey($true)
                if ($key.Key -eq [ConsoleKey]::Enter) { break }
                if ($key.KeyChar -match $keys) { $choice = [string]$key.KeyChar; break }
            }
            Start-Sleep -Milliseconds 100
        }
    } catch {
        Write-Host ''
        info '  (no interactive console: keeping the default [N].)'
    }
    Write-Host ''
} elseif ($choice -ne '3') {
    info '  (non-interactive install: not asking, and registering nothing.'
    # The app's name is $appName on an older Scoop and $app on the
    # current one; the sentence is read by a person, so it names the package
    # either way.
    $package = if ($appName) { $appName } elseif ($app) { $app } else { 'rgy' }
    info "   To install the service silently: `$env:RGY_INSTALLER = 'msi'; scoop install $package)"
}
if ($service) {
    info '  The rgy service is installed on this machine, and it is the daemon: nothing to register.'
    $choice = 'N'
} elseif ($wanted -and -not $hasMsi) {
    # Asked for by a script, and not to be had in this release: said, and
    # not read as "nothing to do".
    warn "RGY_INSTALLER=msi: this release ($version) has no installer that carries the service; nothing was installed"
    $choice = 'N'
}
if ($choice -eq '3') {
    $msiName = "rgy-$version-x86_64.msi"
    $msiUrl = "https://github.com/danalec/rgy/releases/download/rgy-v$version/$msiName"
    $msi = Join-Path $env:TEMP $msiName
    $fetched = $false
    try {
        info "  Downloading $msiName ..."
        Invoke-WebRequest -Uri $msiUrl -OutFile $msi -UseBasicParsing
        # The release publishes the installer's digest beside it.
        $sum = ((Invoke-WebRequest -Uri "$msiUrl.sha256" -UseBasicParsing).Content -split '\s+')[0]
        $actual = (Get-FileHash $msi -Algorithm SHA256).Hash
        if ($sum -ne $actual) { throw "the digest does not match ($sum expected, $actual downloaded)" }
        $fetched = $true
    } catch {
        warn "the installer could not be fetched: $_"
        info '  The service was NOT installed. The binaries Scoop installed work; index once with searchctl.'
    }
    if ($fetched) {
        # The folder is yours to choose: the environment variable for a
        # scripted install, the question for somebody at the keyboard.
        $target = $env:RGY_INSTALL_DIR
        if (-not $target -and [Environment]::UserInteractive) {
            $target = Read-Host '  Folder to install rgy to (Enter = C:\Program Files\rgy)'
        }
        $arguments = @('/i', "`"$msi`"", '/passive', '/norestart')
        if ($target) { $arguments += "INSTALLFOLDER=`"$target`"" }
        # The installer asks two questions of its own: whether there is a
        # service (STARTDAEMON) and whose files it serves (RGY_USER). The
        # defaults are the installer's answers, and the installer is
        # elevated: a standard account that consents with another account's
        # credentials would have the service serving that account's profile
        # -- and the pipe admits that account alone, so this user's own
        # rgxy would be turned away. And a machine that once chose "the
        # files only" has that choice remembered by the installer, which
        # would leave the service out of an install that asked for it. Both
        # are answered here, from the session that runs this hook.
        $arguments += 'STARTDAEMON=1'
        $arguments += "RGY_USER=$env:USERNAME"
        info '  Running the installer: it asks for administrator rights once (a UAC prompt) and'
        info '  returns when the service has started. Its first index is built in the background'
        info '  after that (minutes on a large profile): rgxy answers once it is built.'
        $p = Start-Process -FilePath 'msiexec.exe' -ArgumentList $arguments -Verb RunAs -Wait -PassThru
        # The installer's exit code is not the service: the package was asked
        # for the service, and only the machine says whether it is there.
        $installed = Get-Service rgy-searchd -ErrorAction SilentlyContinue
        if ($p.ExitCode -eq 0 -and $installed) {
            info '  The service is installed and running; its first index may still be building.'
            info '  rgxy and searchctl find it with no option once that is done.'
            info '  Its index and its log are under %ProgramData%\rgy. Scoop''s copy stays for the'
            info '  shims; scoop uninstall leaves the service alone (Programs and Features removes it).'
        } elseif ($p.ExitCode -eq 0) {
            warn 'the installer exited 0 and the service is NOT there: the files are installed, the daemon is not.'
        } else {
            warn "the installer exited with $($p.ExitCode); the service was not installed"
        }
    }
    Remove-Item $msi -ErrorAction SilentlyContinue
} elseif ($choice -match '^[12]') {
    info '  Registering the daemon (no elevation, no dialog) ...'
    # The tool owns the entry, and it is written once. It names Scoop's
    # stable `current`, so a version bump does not leave it pointing at a
    # folder that is gone -- and no registry value is written beside it.
    & (Join-Path $dir 'rgy-autostart.exe') install --binary (Join-Path $dir '..\current\searchd.exe')
    info '  Undo it later with: rgy-autostart uninstall'
    if ($choice -match '^2') {
        # Start whichever login entry `install` wrote (Task Scheduler task or
        # HKCU Run fallback), carrying the exact registered command line.
        $started = $false
        & (Join-Path $dir 'rgy-autostart.exe') start 2>&1 | Out-Null
        if ($LASTEXITCODE -eq 0) {
            $started = $true
        } else {
            $run = Start-Process -FilePath 'schtasks.exe' -ArgumentList '/Run','/TN','rgy-searchd' -Wait -PassThru -WindowStyle Hidden -ErrorAction SilentlyContinue
            if ($run -and $run.ExitCode -eq 0) { $started = $true }
        }
        if ($started) {
            info '  Started now. Check progress with: rgy-autostart doctor'
        } else {
            info '  Could not start in this session; it starts at your next logon.'
            info '  Check status with: rgy-autostart doctor'
        }
    } else {
        info '  Registered. It will start at your NEXT LOGON, not now.'
        info '  To start it sooner: rgy-autostart start (or rgy-autostart doctor).'
    }
} else {
    info '  No login daemon registered. Two things to know:'
    info '   - searchctl needs an INDEX, not a daemon. Index at least once:'
    info '       searchctl --root $env:USERPROFILE --reindex --count ''*'''
    info '   - Try rgxy with nothing installed: Start-Process searchd.exe -ArgumentList ''--root'',$env:USERPROFILE,''--listen'',''pipe:rgy-try''; rgxy.exe --endpoint pipe:rgy-try --query invoice'
    info '     Or just use searchctl for one question. See the README for a daily index timer.'
}
```

And the `uninstaller` hook, which runs while the tool is still there:

```powershell
# Scoop is removing the package. The login entry this package's hook
# registered goes with it -- the daemon's alone, by its name: a launcher
# entry the Windows installer may have put beside it is not Scoop's to
# take. The service, if the installer put it in, is Windows Installer's.
$autostart = Join-Path $dir 'rgy-autostart.exe'
if (Test-Path -LiteralPath $autostart) {
    foreach ($entry in 'rgy-searchd', 'rgy-searchd-avx2', 'rgy-searchd-znver4', 'rgy-searchd-git') {
        & $autostart uninstall --name $entry 2>&1 | Out-Null
    }
}
```

`0.1.10.5`, in the hook, is the first release whose MSI carries the
service; an older MSI is the per-user package, which does not, and is
not offered.

### The build Scoop puts in place

The archive `rgy` installs carries all three builds from
`0.1.10.5` on — the portable one at its root, the AVX2 and Zen 4
ones under `avx2\` and `znver4\` — and nobody is asked which CPU
they have. `rgy` alone carries a `pre_install`: Scoop runs it after
the archive is extracted and before the shims are made, so it asks
the portable `searchctl.exe` which build this machine runs (the
word `rgy --cpu` prints) and puts that build's five binaries at
the root, where the shims point. A machine that runs the portable
build, an archive with one build, or a binary that does not answer
keeps the portable one. `rgy-avx2`, `rgy-znver4` and `rgy-git`
install a build already chosen, and carry no `pre_install`.

```powershell
# The archive this installs carries all three builds from 0.1.10.5 on: the
# portable one at the root, which every x86_64 CPU runs, and the AVX2 and
# Zen 4 ones under avx2\ and znver4\. Nobody is asked which CPU they have.
# The portable searchctl names the build this machine runs (`rgy --cpu` is
# the same word), and that build's five binaries are put at the root,
# where Scoop's shims point. A machine that runs the portable build, an
# archive with one build, or a binary that does not answer keeps the
# portable one.
$tier = ''
try { $tier = (& (Join-Path $dir 'searchctl.exe') --cpu 2>$null | Out-String).Trim() } catch {}
if ($tier -eq 'avx2' -or $tier -eq 'znver4') {
    $build = Join-Path $dir $tier
    if (Test-Path -LiteralPath (Join-Path $build 'searchctl.exe')) {
        foreach ($name in 'searchctl.exe', 'searchd.exe', 'rgy-autostart.exe', 'rgxy.exe', 'rgy.exe') {
            Copy-Item -LiteralPath (Join-Path $build $name) -Destination (Join-Path $dir $name) -Force
        }
        info "rgy: the $tier build is installed: this machine runs it (rgy --cpu says so)."
    } else {
        info "rgy: this machine runs the $tier build; this archive carries only the portable one, which is installed."
    }
}
```

## Rules for the AUR `.install` implementation

AUR `post_install()` runs as **root** during `pacman -U`. It **cannot**
register a daemon in the user's session (a systemd *user* unit belongs to the
user, not to root) and it must not try. So the AUR scriptlet asks the question
in its message and gives the user the two commands to run themselves, in
their own terminal, as their own user. It never prompts with `read` (pacman is
often non-interactive) and never writes to `/root/.config/systemd/user`.

The three AUR scriptlets are byte-identical except for their filename and the
`install=` line in their `PKGBuild`; the `apply-aur-install.sh` helper used to
distribute them adds `install='<pkgname>.install'`, regenerates `.SRCINFO`,
and stops before committing so the diff can be reviewed.
