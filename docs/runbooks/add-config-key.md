# Adding or changing a config key

Target: a `key = value` setting in Noa's config file. The key names, their value spellings and
`+show-config` live in `noa-config`; what a key does lives where it is used, mostly `noa-app`.
Each step below says what reports a step you skip. Run `cargo test -p noa-config` and
`cargo test -p noa-app --lib cli` after the change, then `scripts/verify.sh`.

| # | Step | Where | Reports a miss |
|---|---|---|---|
| 1 | Add the key to `KEYS` (sorted; `Repeatable` if lines accumulate). An older name goes in `ALIASES` | `crates/noa-config/src/keys.rs` | parser: the key is unknown until it is here |
| 2 | Field and default | `StartupConfig` and its `Default` in `crates/noa-config/src/lib.rs` | compiler (step 5 and the struct literals) |
| 3 | Override field, `merge`, `apply_to` | `ConfigOverrides` in `crates/noa-config/src/lib.rs` | compiler (struct literals) |
| 4 | Parser arm. A keyword value (`a`, `b`, `c`) is a type with a `keywords!` table in `crates/noa-config/src/keyword.rs`, parsed with `parse_keyword`; never spell the keywords a second time | `build_overrides` in `crates/noa-config/src/parser/overrides.rs`, values in `parser/values.rs` | `show::tests::every_key_has_a_sample_and_a_parser_arm` (the parser asserts in a debug build) |
| 5 | Print it | `show_config` in `crates/noa-config/src/show.rs` | compiler: `StartupConfig` is destructured without `..` |
| 6 | A non-default sample value | `SAMPLES` in `crates/noa-config/src/show.rs` | `every_key_has_a_sample_and_a_parser_arm`; then `show_config_reads_back_as_the_same_config_for_every_key` checks the printed line reads back. A secret goes in `SECRETS` too |
| 7 | A row in the docs table | `docs/CONFIGURATION.md` (`+explain-config` prints it) | `cli::tests::explain_config_documents_every_key_noa_accepts` in `noa-app` |
| 8 | Use it; decide whether a live reload applies it | `crates/noa-app/src/app/config.rs` (`AppConfig`), `crates/noa-app/src/app/config_reload.rs` (`apply_reloaded_config`) | no automatic check: test the reload path |
| 9 | Settings panel row, if the key gets one. Write keyword values with `ConfigKeyword::keyword` | `crates/noa-app/src/theme_settings/` | `theme_settings::tests::every_committed_row_parses_back_without_a_diagnostic` |
| 10 | Changelog and feature list | `CHANGELOG.md`, `docs/FEATURES.md` | no |

`--import-ghostty-config` keeps every key in `KEYS` (except `config-file`), so a new key is
imported without another change.

## Changing a value's spelling

Change the `keywords!` table. The first spelling of a variant is the one `+show-config` prints and
the Settings panel writes; keep an old spelling as an alias after it, so existing configs still
load. `keyword::tests::every_keyword_type_round_trips` checks that each spelling parses to its
variant and that no spelling is listed twice.
