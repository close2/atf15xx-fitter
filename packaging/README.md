# Packaging & Release Automation

This directory holds the packaging definitions used by `.github/workflows/release.yml` and upstream Linux distributions:

- `nfpm.yaml` — Builds `.deb` (Debian/Ubuntu), `.rpm` (Fedora/RHEL/openSUSE), and `.apk` (Alpine) packages wrapping the static `musl` binaries (`amd64`/`x86_64` and `arm64`/`aarch64`).
- `aur/atf15xx-fitter-bin/PKGBUILD` — Prebuilt static-binary Arch AUR package ([`atf15xx-fitter-bin`](https://aur.archlinux.org/packages/atf15xx-fitter-bin)).
- `aur/atf15xx-fitter/PKGBUILD` — Source-built Arch AUR package ([`atf15xx-fitter`](https://aur.archlinux.org/packages/atf15xx-fitter)).
- `nix/package.nix` — `rustPlatform.buildRustPackage` expression ready for an upstream `NixOS/nixpkgs` PR.

## Upstream Publishing

Pushing a `v*` tag triggers `.github/workflows/release.yml`, which builds release archives and Linux packages and then publishes upstream:

- **`crates.io`:** Enabled via repository variable `ENABLE_CRATES_IO=true`. Publishes [`atf15xx-fitter`](https://crates.io/crates/atf15xx-fitter) using OIDC Trusted Publishing (`rust-lang/crates-io-auth-action@v1`) and skips versions that are already published.
- **Arch AUR:** Enabled via repository variable `ENABLE_AUR=true` and secret `AUR_SSH_PRIVATE_KEY` (unencrypted Ed25519 key; optional variables `AUR_GIT_NAME`, `AUR_GIT_EMAIL`, and `AUR_PACKAGES`). Updates `PKGBUILD` checksums from `SHA256SUMS.txt` and the release tag archive, regenerates `.SRCINFO` inside `archlinux:latest`, verifies `aur.archlinux.org`'s Ed25519 host key fingerprint (`SHA256:RFzBCUItH9LZS0cKB5UE6ceAYhBD5C8GeOBip8Z11+4`), and pushes changes to `master`.

## Manual Retry

To re-run upstream publishing for an existing release tag without rebuilding the release matrix:

```bash
gh workflow run release.yml \
  -f release_tag=vX.Y.Z \
  -f publish_crates=true \
  -f publish_aur=true
```
