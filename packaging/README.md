# Installing & Packaging `qtr`

## From Cargo (all platforms)

```bash
# Latest tagged release
cargo install --git https://github.com/QT-LabX/qtr.git --tag v0.11.0 --force

# From a local clone
cargo install --path . --force
```

## Prebuilt GitHub Release Archives

Every `v*` tag triggers [`.github/workflows/release.yml`](../.github/workflows/release.yml), publishing:
- `qtr-<tag>-x86_64-unknown-linux-gnu.tar.gz`
- `qtr-<tag>-aarch64-apple-darwin.tar.gz`
- `qtr-<tag>-x86_64-pc-windows-msvc.zip`
- `qtr-sbom.cdx.json` (CycloneDX SBOM)
- `SHA256SUMS.txt`
- Keyless Sigstore / SLSA build provenance (`gh attestation verify <archive> --repo QT-LabX/qtr`)

## Package-Manager Templates

- **Homebrew (`macOS` / `Linux`):** [`homebrew/qtr.rb`](homebrew/qtr.rb) — copy into `QT-LabX/homebrew-tap` and replace `sha256` values from `SHA256SUMS.txt`.
- **Scoop (`Windows`):** [`scoop/qtr.json`](scoop/qtr.json) — copy into a Scoop bucket and replace `hash` from `SHA256SUMS.txt` (includes `checkver` + `autoupdate`).
