# Mutation score (auth & cron)

Measured on 2026-12-15 UTC at [75b06f7d657f608083fa93246ba652863eb8e470](https://github.com/yungSNAT/reformed-agent/commit/75b06f7d657f608083fa93246ba652863eb8e470) across three core security and scheduling files:

- [`crates/hermes-auth/src/credential_view.rs`](https://github.com/yungSNAT/reformed-agent/blob/75b06f7d657f608083fa93246ba652863eb8e470/crates/hermes-auth/src/credential_view.rs)
- [`crates/hermes-auth/src/store_key.rs`](https://github.com/yungSNAT/reformed-agent/blob/75b06f7d657f608083fa93246ba652863eb8e470/crates/hermes-auth/src/store_key.rs)
- [`crates/hermes-cron/src/silent.rs`](https://github.com/yungSNAT/reformed-agent/blob/75b06f7d657f608083fa93246ba652863eb8e470/crates/hermes-cron/src/silent.rs)

**74.0%** from **77 caught**, **27 missed**, and **0 timed out** (**104 viable mutants**; 6 excluded for compilation errors in mutated source).

In addition to this periodic baseline, every ready pull request runs the live diff-scoped mutation gate in [`.github/workflows/mutants.yml`](../workflows/mutants.yml) (`cargo mutants --in-diff`), requiring newly changed production code to kill its mutants before merge.

## Per-package summary

| Package & files | Caught | Missed | Timed out | Unviable | Score |
| --- | ---: | ---: | ---: | ---: | ---: |
| `hermes-auth` (`credential_view.rs`, `store_key.rs`) | 73 | 27 | 0 | 6 | 73.0% |
| `hermes-cron` (`silent.rs`) | 4 | 0 | 0 | 0 | 100.0% |
| **Total** | **77** | **27** | **0** | **6** | **74.0%** |

## Missed mutants (27)

Most surviving mutants are in OS-keyring adapter methods (`OsKeyVault`, `os_entry`, `platform_vault`, `map_keyring_*`) that require a live desktop keyring service rather than unit tests, plus four HMAC pad-operation mutants and accessor boundary checks (`8` in `credential_view.rs` + `19` in `store_key.rs` = `27`):

- `crates/hermes-auth/src/credential_view.rs:58` — `hmac_sha256_prefix`: replace `^=` with `|=` / `&=` (2)
- `crates/hermes-auth/src/credential_view.rs:59` — `hmac_sha256_prefix`: replace `^=` with `|=` / `&=` (2)
- `crates/hermes-auth/src/credential_view.rs:117` — `allowlist_scopes`: replace `>` with `>=` (1)
- `crates/hermes-auth/src/credential_view.rs:167` — `CredentialView::has_access_token`: return `true` (1)
- `crates/hermes-auth/src/credential_view.rs:172` — `CredentialView::has_refresh_token`: return `true` (1)
- `crates/hermes-auth/src/credential_view.rs:177` — `CredentialView::expires_at`: return `None` (1)
- `crates/hermes-auth/src/store_key.rs:63, 71` — `os_entry`: return `Ok(Default::default())` (2)
- `crates/hermes-auth/src/store_key.rs:78` — `map_keyring_get`: return `Ok(None)` / `Ok(Some(""))` / `Ok(Some("xyzzy"))` (3)
- `crates/hermes-auth/src/store_key.rs:88` — `map_keyring_delete`: return `Ok(())` (1)
- `crates/hermes-auth/src/store_key.rs:97` — `OsKeyVault::get`: return `Ok(None)` / `Ok(Some(""))` / `Ok(Some("xyzzy"))` (3)
- `crates/hermes-auth/src/store_key.rs:101` — `OsKeyVault::set`: return `Ok(())` (1)
- `crates/hermes-auth/src/store_key.rs:107` — `OsKeyVault::delete`: return `Ok(())` (1)
- `crates/hermes-auth/src/store_key.rs:111` — `OsKeyVault::on_by_default`: return `false` / `true` (2)
- `crates/hermes-auth/src/store_key.rs:118` — `platform_vault`: return `None` / `Some(Default)` (2)
- `crates/hermes-auth/src/store_key.rs:221` — `report`: delete `!` (1)
- `crates/hermes-auth/src/store_key.rs:260, 262` — `entry_name`: delete `!` / delete match arm (2)
- `crates/hermes-auth/src/store_key.rs:529` — `read_key_file`: replace `e.kind() == ErrorKind::NotFound` guard with `true` (1)

Rust mutation score v1 uses `floor(1000 × caught / (caught + missed + timed out)) / 10`. No extra exclusions beyond unviable (compile-error) mutants.

## Reproduce the measurement

Use a disposable checkout of the measured commit on Linux x86-64 with Rust 1.99.1 and `cargo-mutants` 27.1.0:

~~~sh
export CARGO_PROFILE_TEST_DEBUG=0 CARGO_TERM_COLOR=never
cargo mutants --no-config --no-shuffle --package hermes-auth \
  --file crates/hermes-auth/src/store_key.rs \
  --file crates/hermes-auth/src/credential_view.rs \
  --cargo-arg=--locked --cargo-arg=--lib --jobs 4 --timeout 90
cargo mutants --no-config --no-shuffle --package hermes-cron \
  --file crates/hermes-cron/src/silent.rs \
  --cargo-arg=--locked --cargo-arg=--lib --cargo-test-arg=silent::tests:: --jobs 2 --timeout 90
~~~
