# Releasing

Releases are built and published from a dev machine (no CI round-trip):

```powershell
pwsh scripts/release.ps1 -Bump   # bump patch version, commit, build, tag, publish
pwsh scripts/release.ps1         # publish the version currently in Cargo.toml
```

Requires `gh` (authenticated) and the Rust MSVC toolchain. CI (`.github/workflows/ci.yml`) is manual-only.


## Release asset contract

Every GitHub release `vX.Y.Z` of `mathiassol/MCAP` carries exactly these assets:

| Asset             | Content                                                                 |
|-------------------|-------------------------------------------------------------------------|
| `MCAP.exe`        | The app (`target/release/mcap.exe`, renamed).                           |
| `MCAP.exe.sha256` | Lower-case hex SHA-256 of `MCAP.exe` — the 64 hex chars only, no file name, no newline. |
| `MCAP-Setup.exe`  | The installer (`target/release/mcap-setup.exe`). It never embeds the app; every copy installs whatever release is latest at run time. |
| `install.ps1`     | Copy of `scripts/install.ps1`.                                          |

Consequences that must stay true:

- `https://github.com/mathiassol/MCAP/releases/latest/download/<asset>` always resolves for all four
  assets. GitHub's `releases/latest` is the newest **non-draft, non-prerelease** release, so stable
  releases must not be marked prerelease or left as drafts, and every stable release must carry all
  four assets.
- Tags with a pre-release suffix (`v1.2.0-rc.1`) are published as prereleases automatically and are
  never picked up by Setup or the in-app updater.
- Asset names are case-sensitive in URLs; do not rename them.
- The release tag must equal `v` + `[workspace.package] version` in the root `Cargo.toml`
  (the release workflow fails otherwise). The updater compares versions with SemVer.

Consumers of the contract: `crates/mcap-update` (`latest_release`, `check_latest`,
`download_and_stage`), `apps/mcap-setup`, `scripts/install.ps1`, `scripts/install.cmd`.

## Cutting a release

1. Bump `version` under `[workspace.package]` in `Cargo.toml` (e.g. `0.2.0`), run
   `cargo build --workspace` so `Cargo.lock` is updated, commit.
2. Tag and push:
   ```
   git tag v0.2.0
   git push origin main v0.2.0
   ```
3. `.github/workflows/release.yml` then: checks the tag against the workspace version, builds the
   workspace in release mode, runs the tests, stages the four assets (computing `MCAP.exe.sha256`),
   creates the GitHub release with generated notes (`gh release create --generate-notes`), and
   re-downloads `MCAP.exe` + `MCAP.exe.sha256` to verify the published digest.
4. Smoke test on a clean machine / VM:
   ```
   irm https://raw.githubusercontent.com/mathiassol/MCAP/main/scripts/install.ps1 | iex
   ```

To redo a failed release: delete the GitHub release and the tag (`gh release delete v0.2.0
--cleanup-tag`), fix, tag again.

## How installation works

- **MCAP-Setup.exe** (`apps/mcap-setup`): queries
  `https://api.github.com/repos/mathiassol/MCAP/releases/latest`; if the API is rate limited or
  unavailable it resolves the `releases/latest/download/MCAP.exe` redirect instead. Downloads
  `MCAP.exe`, verifies it against `MCAP.exe.sha256`, installs to
  `%LOCALAPPDATA%\Programs\MCAP\MCAP.exe`, creates Start Menu + Desktop shortcuts, writes
  `HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\MCAP`, and starts MCAP. Per-user,
  never elevates. If MCAP is running it offers to close it (silent mode: asks it to close, waits
  30 s, then swaps the exe in place and skips the relaunch).
  - Flags: `--silent`, `--no-launch`, `--uninstall [--silent] [--purge]`, `--help`.
  - Exit codes: `0` ok, `1` error, `2` no release published, `3` offline, `4` checksum mismatch,
    `5` another Setup is running, `1602` cancelled.
  - Log: `%LOCALAPPDATA%\MCAP\setup.log`.
  - Testing hook: `MCAP_RELEASE_API=<url of a release JSON>` replaces the GitHub API URL
    (e.g. a local `python -m http.server` serving a mock release).
- **install.ps1 / install.cmd**: download `releases/latest/download/MCAP-Setup.exe` to `%TEMP%` and
  run it with `--silent`, so the result is identical to running Setup by hand. `MCAP_NO_LAUNCH=1`
  skips starting MCAP; `MCAP_SETUP_URL` overrides the download URL.
  `install.cmd` must keep CRLF line endings (`scripts/.gitattributes` stores it verbatim).
- **In-app updates** (`crates/mcap-update`): `check_latest(current)` → `download_and_stage` →
  `apply_and_restart` (renames the running `MCAP.exe` to `MCAP.exe.old`, moves the new exe in,
  relaunches with the same arguments); `cleanup_old()` removes `.old` at the next start. Users opt
  out via `set_updates_enabled(false)` (`%LOCALAPPDATA%\MCAP\update.json`) or
  `MCAP_NO_UPDATE_CHECK=1`.
- **Uninstall**: "Installed apps" runs `"…\MCAP.exe" --uninstall`, handled by
  `mcap_update::handle_cli()`: removes shortcuts and the registry entry, then deletes the install
  directory from a short-lived `cmd.exe` after MCAP exits. User data in `%LOCALAPPDATA%\MCAP` is
  kept unless `--purge` is given.

## App icon

`assets/icon/make_icon.py` (standard library only) regenerates `mcap.ico` (16–256 px) and
`mcap.png`. `assets/icon/mcap.rc` + `app.manifest` are embedded into both executables by their
`build.rs` (see `assets/icon/build.rs.example`).
