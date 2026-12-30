# CI and installers

- Pull requests and pushes to `main` start four independent jobs in `ci.yml`. Format runs on Ubuntu. Each platform runs Clippy and workspace tests on one runner. Linux runs Python regressions. Linux and macOS run the Sparkle state tests.
- On `main`, each successful platform continues directly to packaging. Linux x64 deb, Windows x64 Inno Setup installer and macOS ARM64 DMG and update ZIP are retained with checksums and manifests for seven days.
- Tag pushes run `release.yml`. Signing requires a successful `main` CI run for the exact tag commit. Expired installers trigger a three-platform packaging-only call to `ci.yml`. PR builds cannot supply release artifacts.

The package version comes from `crates/alacrterm/Cargo.toml`; update it before tagging (recommended tag: `v<version>`). Build manually with `cargo build --release --locked -p alacrterm`, then `python scripts/packaging/package.py` on the matching OS/architecture. Python 3.11+ is required. Windows needs Inno Setup 6; macOS needs Xcode command-line tools; Linux needs dpkg-deb. Global themes and terminal palettes are installed beside the executable under `themes/global` and `themes/terminal`; bundled WayX runtime files and Windows ConPTY files from `plugins/windows/conpty` are installed under `plugins/conpty`. Packaged WayX directories are installed directly under `plugins/wayx-<platform>-<architecture>`, without the source tree's platform directory.

Application icons use `assets/app-icon.svg` as the single source. Derived files are committed in `assets/`: `app-icon.ico` for Windows (16/24/32/48/64/128/256px), `app-icon-128.png` / `app-icon-256.png` for Linux, and `app-icon.icns` for macOS (128/256/512/1024px). Packaging only copies them. After editing the SVG, install the manual generator's dependencies with `python -m pip install -r scripts/packaging/requirements-icons.txt`, run `python scripts/packaging/generate_icons.py`, and commit the outputs. The generator removes existing transparent SVG margins, gives Windows/Linux a one-pixel border, and centers macOS artwork at 824/1024 of the canvas. Windows ICO and Linux PNG frames of the same size are identical. CairoSVG/Pillow are needed only for manual regeneration, not packaging or CI.

All macOS packages use ad-hoc signing without Developer ID signing or notarization; tag releases still require Sparkle upgrade signatures. macOS may block the first launch; after attempting to open the app, allow it in System Settings → Privacy & Security. Windows installers are not Authenticode signed. Release publishing waits for checks, tests and all three packages to succeed. See [online update setup](../../docs/architecture.md#在线升级) for required public keys, secrets and native acceptance checks.

Release-build user configuration (`settings.json`, `sessions.json`, optional `vault.key` and `keymap.json`) is stored exclusively in the system user configuration directory:

- Windows: `%APPDATA%\Alacrterm` (Roaming).
- Linux: `$XDG_CONFIG_HOME/alacrterm`, default `~/.config/alacrterm`.
- macOS: `~/Library/Application Support/Alacrterm`.

Debug/development builds instead read and write the repository-root `config/` directory, which is git-ignored and not packaged. There is no fallback between development and release configuration. Configuration directories are created on first save. Installation/source directories are not read for user configuration, and installers do not include user credentials. Bundled themes stay beside the executable.

CI workflows call the standalone scripts in this directory for Sparkle preparation, build identity/integrity manifests, CI resolution, artifact download/validation, signing, feed generation and publication. Python regression tests live in `scripts/test`; run them with `python -m unittest discover -s scripts/test -p 'test_*.py'`. The native Sparkle state regression test is available through `bash scripts/test/test_sparkle_state.sh`.

## Release identity and publication

`artifacts.py` records commit, version, run ID/attempt, public-key fingerprints, and the exact files with sizes/SHA-256 in `build-<platform>.json`. Downloads must match the tag SHA, selected successful source run, current public keys and complete three-platform file set. Failed-job reruns may contribute different attempts within the same run. A key change requires rebuilding the installers; it cannot be repaired by signing old binaries with a new key.

`resolve_ci.py` waits up to 95 minutes for main CI. Missing runs fail after five minutes with a push-to-branch instruction. Failed/cancelled runs fail immediately. Expired artifacts are rebuilt; recent missing/duplicate platforms fail rather than mixing sources. Rebuild artifacts belong to the current Release run and are consumed only after its reusable CI matrix succeeds.

`publish_release.py` passes all attachments to `gh release create --draft`, then publishes when upload succeeds. There is no draft recovery, remote attachment re-download/verification, publication manifest, or already-published precheck. An existing release causes creation to fail instead of overwriting assets. Clean up an incomplete draft manually before retrying. Installer provenance, file hashes and signatures are still checked before publication.

Publication is serialized with `cancel-in-progress: false`. GitHub concurrency is not a FIFO queue and may replace pending runs; rerun a cancelled pending release if needed. Numeric stable-version comparison prevents older releases from replacing latest. Manual publication outside this workflow is not covered by its concurrency lock.

Format has a five-minute limit. Platform jobs have 90 minutes each, CI resolution has 100 minutes and signing and publication have 30 minutes each. PR runs cancel obsolete PR runs; branch runs are retained because tags may depend on their results. Rust caches are separated by platform. The pinned Sparkle archive is cached and revalidated by SHA-256 before extraction. CI uses Python 3.12; local scripts require 3.11+.

None of these checks performs an actual Windows installation, macOS application replacement or privileged Linux package installation. Those still require native acceptance tests.
