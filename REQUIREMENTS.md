# REQUIREMENTS

product requirements for `reap`. it is never okay to regress on these in a
release.

## forges

- [R1] install release assets from github, gitlab, codeberg, and other gitea or
  forgejo instances, detected from the repository url.
- [R2] allow the forge to be overridden for self-hosted instances.

## authentication

- [R2a] allow a personal api token, supplied with `--token` or via the
  `GITHUB_TOKEN`/`GITLAB_TOKEN`/`GITEA_TOKEN` environment variables, for higher
  rate limits and private repositories. `--token` overrides the environment.
- [R2b] never persist tokens to disk.

## commands

- [R3] `query <url>` shows a repository's releases (marking the latest); given a
  release url it shows that release's assets (marking the auto-selected one).
- [R3a] `install`/`query` accept bare hosts (`github.com/...`), normalized to
  `https://`, and a direct download url is installed by fetching it directly.
- [R4] `install [-a <glob>] [-d <dest>] <url>` downloads a release asset,
  marks it executable, and installs it.
- [R5] `-a` selects the asset by glob.
- [R5a] when `-a` is omitted, ignore assets that are not a single-binary install
  for the host (checksum/signature/doc sidecars, other-os builds, distro
  packages) and prefer the asset matching the host arch. an empty or
  still-ambiguous result is an error.
- [R5b] when an asset is an archive (`.tar.gz`/`.tgz`/`.tar.xz`/`.tar.bz2`/
  `.tar.zst`/`.tar`/`.zip`), extract it and install the single binary it
  contains. `--bin <name>` selects the binary from a multi-file archive.
- [R5c] an appimage delivered inside an archive is extracted and still treated
  as an appimage for desktop integration.
- [R6] `-d` overrides the install destination (a file path, or a directory).
- [R7] `update [names...]` re-installs newer releases, reusing the stored
  install parameters; with no names it updates everything.
- [R8] `list` shows every package reap manages.
- [R8b] `list [prefix]` filters to packages whose install path is under the
  given directory; with no prefix it shows all (R8).
- [R8a] `info [names...]` dumps the full recorded configuration (match, bin,
  dest, tag, forge, launcher paths, ...) for the named or all packages.
- [R9] `uninstall <names...>` removes the binary and any launcher artifacts.

## parameters and state

- [R10] every parameter used to install a package is persisted so updates reuse
  it without the user re-specifying anything.
- [R10a] each package has a unique key (derived from `--name`, the destination
  filename, or the repo name, with a numeric suffix on clash) so same-named
  packages at different locations never overwrite each other.

## safety

- [R11] confirm before making changes by default.
- [R12] `-y` skips confirmation.
- [R13] `-n` is a dry run: report intent and change nothing.

## feedback

- [R13a] show a progress indicator while fetching assets (on an interactive
  terminal; stay silent when output is not a tty).
- [R13b] report where desktop launcher and icon files are written.

## desktop integration

- [R14] for appimage desktop apps, install a .desktop launcher and icon that
  point at the installed binary (gearlever style).
- [R15] remove those launcher artifacts on uninstall.
- [R16] allow disabling launcher creation (`--no-desktop`) and forcing it
  (`--desktop`).
- [R16a] `reintegrate [names...]` rebuilds launchers and icons for installed
  appimages from their recorded binaries.

## paths

- [R17] default to xdg locations: binaries in ~/.local/bin, launchers in
  ~/.local/share/applications, icons in ~/.local/share/icons/reap, and state
  in ~/.local/state/reap.

## supply chain

- [R18] keep external dependencies to a minimum.
