# Repository Guidelines

## Safety

- New dependencies, `Cargo.lock` changes, `vendor/`, release signing
  (`.github/workflows/release.yml`, `scripts/release.sh`) and the gate itself
  (`scripts/verify.sh`, `.github/workflows/ci.yml`, this file) need the
  maintainer's agreement before the change is made.
- No secret, signing identity or notarization credential is printed, committed
  or pasted into a file.
- No test is deleted, skipped or `#[ignore]`d to make a check pass, and no lint
  is silenced with `#[allow]` to the same end.
