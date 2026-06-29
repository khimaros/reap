# ROADMAP

```
[ ] checksum/signature verification of downloaded assets
[ ] update --check (report available updates without installing)
[ ] pin/follow a specific release tag instead of latest
[ ] multi-binary/data archives: install a whole bundle (several binaries plus
    data files) from one archive instead of extracting a single binary

[x] install.sh adds the bin dir to ~/.bashrc when it is missing from PATH
[x] basic project scaffolding (cargo, makefile, docs)
[x] repository url parsing and forge detection
[x] github/gitea release api client
[x] gitlab release api client
[x] list command
[x] install command with -m glob and -d destination
[x] persist install parameters as state
[x] update command reusing stored parameters
[x] list-installed command
[x] uninstall command
[x] confirmation prompt, -y assume-yes, -n dry-run
[x] personal api tokens via --token and forge env vars
[x] appimage desktop launcher integration (add/remove)
[x] end-to-end integration tests
[x] archive assets (.tar.*/.zip) with single-binary extraction
[x] platform-aware default asset selection (skip checksums, match os/arch)
[x] --bin to pick a binary from a multi-file archive
[x] progress indicator during fetches
[x] info command dumping recorded package configuration
[x] prefer scalable/high-resolution appimage icons for launchers
[x] reintegrate command to rebuild desktop launchers/icons
[x] crisp launcher icons via absolute-path Icon= (best svg/png source)
[x] direct download urls (non-forge hosts, redirect-aware)
[x] query command: list releases, or a release's assets, marking the default
[x] rename list -> query and list-installed -> list
[x] robust per-host asset selection (foreign os/arch, packages, boundary tokens)
[x] selection regression tests for real-world release manifests
[x] normalize bare urls to https
[x] unique state keys derived from the destination filename
[x] list [prefix] filters installed packages by install-path prefix
[x] tabular list output; drop double-space separators for single space
[x] direct downloads: version from the redirect destination (install + update check)
[x] default the confirmation prompt to yes ([Y/n])
[x] rename project rinst -> reap (crate, binary, env vars, paths, docs)
[x] automatic github releases on a tagged commit (static musl x86_64 + aarch64)
[x] curl | bash install script that self-registers reap for `reap update`
[x] regex matching for --asset/--tag (/.../-delimited) for selections globs
    cannot express (e.g. exclude an -experimental build via an anchored regex)
```
