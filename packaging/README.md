# Packaging & Upstream Publishing Setup

This directory holds the packaging definitions used by `.github/workflows/release.yml` and upstream Linux distributions:

- `nfpm.yaml` — Builds `.deb` (Debian/Ubuntu), `.rpm` (Fedora/RHEL/openSUSE), and `.apk` (Alpine) packages wrapping the static `musl` binaries (`amd64`/`x86_64` and `arm64`/`aarch64`).
- `aur/atf15xx-fitter-bin/PKGBUILD` — Prebuilt static-binary Arch AUR package.
- `aur/atf15xx-fitter/PKGBUILD` — Source-built Arch AUR package.
- `nix/package.nix` — `rustPlatform.buildRustPackage` expression ready for an upstream `NixOS/nixpkgs` PR.

## 1. `crates.io` Publishing Setup

`crates.io` does **not** allow Trusted Publishing (OIDC) for the very first publication of a brand-new crate. Do the initial publish once with an API token, then switch to passwordless OIDC:

1. Sign in at [crates.io](https://crates.io/) with your GitHub account.
2. Create an API token at **Account Settings → API Tokens** (`https://crates.io/settings/tokens`) with scope **`publish-new`** (and `publish-update`).
3. Publish `v1.0.1` once (either locally with `cargo publish --locked`, or by temporarily adding GitHub repo secret `CARGO_REGISTRY_TOKEN` and running the backfill command below).
4. In the `atf15xx-fitter` crate **Settings → Trusted Publishing** tab on crates.io, add GitHub:
   - **Repository owner:** `close2`
   - **Repository name:** `atf15xx-fitter`
   - **Workflow filename:** `release.yml`
   - **Environment:** *(leave empty unless you add a GitHub Environment)*
5. Delete the temporary `CARGO_REGISTRY_TOKEN` GitHub secret and revoke the API token on crates.io.
6. Set GitHub repository variable `ENABLE_CRATES_IO` = `true` (**Settings → Secrets and variables → Actions → Variables**). Future `v*` tags will publish via OIDC automatically.

## 2. Arch Linux AUR Publishing Setup

AUR uses SSH keys (not API tokens):

1. Create or log into your account at [aur.archlinux.org](https://aur.archlinux.org/register).
2. Generate a dedicated passwordless Ed25519 key pair:
   ```bash
   ssh-keygen -t ed25519 -N "" -C "github-actions-aur" -f ~/.ssh/aur_ci
   ```
3. Paste the contents of `~/.ssh/aur_ci.pub` into **My Account → SSH Public Key** on `aur.archlinux.org`.
4. Add the private key (`cat ~/.ssh/aur_ci`) as GitHub Actions secret **`AUR_SSH_PRIVATE_KEY`** (**Settings → Secrets and variables → Actions → Secrets**).
5. Optionally set repository variables:
   - `AUR_GIT_NAME` (defaults to `Christian Loitsch`)
   - `AUR_GIT_EMAIL` (defaults to `git@3.141.email`)
   - `AUR_PACKAGES` (defaults to `atf15xx-fitter-bin atf15xx-fitter`)
6. Set GitHub repository variable **`ENABLE_AUR`** = `true`.

The workflow verifies `aur.archlinux.org`'s official Ed25519 host key fingerprint (`SHA256:RFzBCUItH9LZS0cKB5UE6ceAYhBD5C8GeOBip8Z11+4`) before pushing.

## 3. Backfilling `v1.0.1` After Adding Secrets

Once you have added the `crates.io` token / AUR SSH key, trigger the upstream-only jobs without rebuilding the release matrix:

```bash
# Backfill both crates.io and AUR for v1.0.1
gh workflow run release.yml \
  -f release_tag=v1.0.1 \
  -f publish_crates=true \
  -f publish_aur=true
```
