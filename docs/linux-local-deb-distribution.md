# Linux local DEB distribution

## Distribution decision

Ubuntu and Debian use a locally downloaded `.deb` package installed through APT.
The project does not operate a PPA or a dedicated APT repository. Users do not
add a source-list entry, install a repository keyring, or change
`/etc/apt/sources.list`.

The package is named `tyut-keepalive-cli` and installs the native Rust binary
at `/usr/bin/tyut-keepalive-cli`. Linux remains CLI-only. The package does not
start the per-user service during installation; users explicitly run
`setup` and `start` after installing and opening their user session.

## Package build

The release pipeline builds the CLI once in the existing Ubuntu 20.04 container
and reuses that exact binary for both the standalone TAR.GZ and DEB. The
`cargo-deb` tool is pinned to 3.8.0 and is used with `--no-build`, so package
creation does not trigger a second Rust compilation.

The DEB uses Cargo-derived shared-library dependencies (`depends = "$auto"`)
and includes the MPL license plus the exact-source third-party notices archive.
The package is tested in the same clean Ubuntu 20.04 container by inspecting
its metadata, installing it with APT, invoking `--version`, and removing it.

## Release integrity

The DEB is signed with the existing Tauri/Minisign release key. The matching
`.deb.sig` is uploaded beside it. Both files are included in
`SHA256SUMS.txt`, and release assembly verifies the detached signature and
its trusted version/file-name comment before creating the release draft.

For an existing installation, verify a newer DEB before installing it:

```sh
tyut-keepalive-cli verify-update ./TYUT-Keepalive-CLI-vX.Y.Z-linux-x64.deb ./TYUT-Keepalive-CLI-vX.Y.Z-linux-x64.deb.sig
sudo apt install ./TYUT-Keepalive-CLI-vX.Y.Z-linux-x64.deb
```

The verification command rejects same-version and older packages. For a first
installation, download the DEB and `SHA256SUMS.txt` from the official GitHub
Release over HTTPS, then verify the exact asset entry before installation:

```sh
grep -F 'TYUT-Keepalive-CLI-vX.Y.Z-linux-x64.deb' SHA256SUMS.txt | sha256sum -c -
```

## Install, upgrade and remove

Install:

```sh
sudo apt install ./TYUT-Keepalive-CLI-vX.Y.Z-linux-x64.deb
```

APT resolves runtime dependencies from the user's existing Ubuntu/Debian
sources. No TYUT repository is added.

Upgrade: download the newer DEB and run the same `apt install ./file.deb`
command. Because no project APT source is configured, `apt upgrade` does not
automatically discover TYUT Keepalive releases.

Remove the program:

```sh
sudo apt remove tyut-keepalive-cli
```

The package has no maintainer scripts and does not delete per-user credentials,
configuration, telemetry or logs under the home directory.

## Compatibility

The first DEB target is amd64. The Linux CLI release is built on Ubuntu 20.04
with GLIBC 2.31 as the compatibility ceiling, covering Ubuntu 20.04 and newer
and Debian 11 and newer on x86_64. Other architectures are not implied by this
package.

The standalone signed TAR.GZ remains available as a manual fallback.
