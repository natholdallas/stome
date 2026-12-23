# Repository Guidelines

## Project Overview

`stome` is a small, Linux-only Rust CLI + TUI for browsing installed Steam games from local Steam libraries and launching them through Steam. It locates Steam roots, scans `appmanifest_*.acf` files, parses the required VDF documents, displays libraries in terminal UI or script-friendly JSON, and starts Steam or games via each root's `steam.sh`.

The project is intentionally minimal: a single binary, no async runtime, no CLI framework, no serializer crate, no Steamworks integration, and no CI or repository scripts.

## Architecture & Data Flow

```text
argv / environment (STOME_ROOT, HOME, XDG_*, FAKEHOME, PATH)
  |
  v
main::parse_command -> Subcommand
  |
  +-- list / launch / tui
  |     +-- discover_with_clients (main.rs)
  |           +-- steam::Env + steam::scan_clients (/proc)
  |           +-- steam::discover -> Install { root, home }
  |
  +-- list   -> library::scan_games(root) -> human or JSON output
  +-- launch -> scan_games -> validate appid -> steam::launch_request
  +-- tui    -> tui::run(Install) -> App::load -> scan_games + client state + last user
```

Key architectural rules:

- `src/main.rs` owns argument parsing, command dispatch, output formatting, exit codes, and stderr error rendering.
- `src/library.rs` converts a Steam root into a filtered, deduplicated `Vec<Game>` by parsing manifests through `vdf`, checking installation directories, and filtering known Steam tools/runtimes.
- `src/steam.rs` owns installation discovery, `/proc` client detection, static `.desktop`/PATH-wrapper analysis, login/launch spawning, and `last_user` lookup.
- `src/vdf.rs` is a targeted lexer/parser for only three document types: app manifests (`AppState`), `libraryfolders.vdf`, and `loginusers.vdf`. Unknown blocks and nested fields are ignored; credentials such as `ConnectCache` are not extracted.
- `src/tui.rs` is a synchronous `crossterm` event loop with a single `App` state object and hand-rendered ANSI frames. It depends on `library`/`steam`; domain modules do not depend on the TUI or CLI.
- Steam operations never link Steam APIs. They call `<install.root>/steam.sh` as an argument vector, with `HOME` set to `install.home`.

Discovery priority in `steam::discover`: explicit `--steam-root`/path -> newest running Steam client -> current `FAKEHOME`/`HOME` installation -> statically inferred fakehome from `.desktop` or PATH wrapper -> conventional Steam directories. A valid root requires executable `steam.sh` and a `steamapps/` directory.

## Key Directories

- `src/` — all application modules; there is no `lib.rs`, workspace, or extra binary target.
  - `src/main.rs` — entry point, CLI parser, commands, output formatting.
  - `src/library.rs` — library scanning, manifest filtering, formatting helpers.
  - `src/steam.rs` — Steam discovery, process detection, shell/desktop parsing, spawn logic.
  - `src/vdf.rs` — minimal VDF lexer/parser.
  - `src/tui.rs` — terminal UI, event handling, rendering.
- `tests/` — end-to-end binary integration tests (`tests/cli.rs`).
- `target/` — generated Cargo artifacts; ignored and should not be edited or committed.

## Development Commands

Standard Cargo commands (there are no scripts, Makefile, or CI workflows):

```bash
cargo build                       # debug binary
cargo build --release             # optimized binary
cargo run -- list                 # run subcommand
cargo run -- list --json --steam-root /path/to/steam
cargo test                        # unit + integration tests
cargo test --test cli             # CLI integration tests only
cargo test library::tests         # module-focused tests
cargo test --test cli login_and_launch_follow_running_client_state
cargo check --all-targets
cargo fmt --check                 # default rustfmt config; none committed
cargo clippy --all-targets -- -D warnings
```

CLI surface: `tui [--steam-root <path>]`, `login [--account <name>] [--steam-root <path>]`, `list [--json] [--steam-root <path>]`, `launch <appid> [--steam-root <path>]`, `--help`, `--version`. `--steam-root` may appear before or after the subcommand. Explicit root precedence is `--steam-root` then non-empty `STOME_ROOT`, then auto-discovery.

## Code Conventions & Common Patterns

- **Style and naming:** standard Rust formatter defaults; `snake_case` functions/modules, `PascalCase` types, explicit domain errors such as `ScanError`, `SteamError`, `VdfError`, `TuiError`.
- **Error handling:** each module defines a focused error enum with `Display`, `std::error::Error`, and `source()` where useful; convert errors with `From`. CLI maps errors to documented exit codes; recoverable TUI actions become an on-screen `message` instead of exiting.
- **CLI contract:** exit `0` on success (including `BrokenPipe` while writing stdout), `1` on runtime failures, `2` on usage errors/invalid explicit root/non-TTY TUI. Errors go to stderr prefixed with `stome:`. Keep `USAGE`, parser behavior, output formatting, and exit-code tests in sync when changing CLI behavior.
- **Output safety:** human-readable text is sanitized of control characters; JSON is built manually and must escape quotes, backslashes, and control bytes. Terminal rendering must use `unicode_width` and strip/control-sanitize characters so CJK/wide names and malicious terminal input do not break layout.
- **Filesystem and parsing:** synchronous `std::fs` only. Prefer tolerant parsing at boundaries: unreadable root `steamapps/` is fatal, but corrupt/missing `libraryfolders.vdf` and individual invalid manifests are skipped. Library entries are scanned in index order, valid duplicates keep the first-seen appid, and install directories must be a single normal path component. Manifest ordering is by filename; final game ordering is by lowercase `search_name` then `appid`.
- **Steam wrapper analysis:** `.desktop` `Exec=` lines and PATH `steam` wrapper scripts are parsed statically (quotes, `env`/`export`/leading assignments, `HOME`/`FAKEHOME`/`XDG_DATA_HOME`/`~` expansion, known variable expansion only). Never execute wrapper scripts during discovery. Script inspection has a 64 KiB limit and requires a shebang.
- **Process spawning:** use argument vectors, not shell concatenation. Login runs `steam.sh -silent [-login <account>]`; launch requires a detected running client and runs `steam.sh -applaunch <appid>`. Detached clients use null stdio, a separate process group, and a reaper thread. Validate account names: non-empty, no leading `-`, no control characters.
- **TUI state and lifecycle:** keep state in `App` (`games`, filtered `visible` indices, stable `selected_appid`, `offset`, `page_rows`, `running`, `last_user`, `message`); reuse a frame buffer. Install raw mode/alternate screen through `TerminalGuard` (RAII) and restore before panic via the panic hook. Re-filter/reload should preserve the selected appid when still visible.
- **Dependencies:** keep the dependency set minimal. `crossterm` intentionally disables default features and enables only `events`; `unicode-width` is the only other dependency. Avoid introducing async frameworks, heavyweight CLI/serialization crates, or extra runtime services unless clearly necessary.
- **Testing conventions:** add module tests in `#[cfg(test)] mod tests` for pure/domain behavior and CLI end-to-end cases in `tests/cli.rs`. Use isolated temp directories, unique fixture paths, explicit `Env` values, and cleanup guards; never mutate global environment variables or use fixed shared temp paths.

## Important Files

- `src/main.rs` — binary entry point; `USAGE`, `parse_command`, command runners, output rendering, exit-code and stderr mapping.
- `src/steam.rs` — discovery precedence, `Install`/`ClientInfo`/`Env`, `/proc` scanning, wrapper/script parsers, login/launch requests.
- `src/library.rs` — `Game`, `ScanError`, `scan_games`, tool filtering, size/control-character helpers.
- `src/vdf.rs` — `parse_appmanifest`, `parse_libraryfolders`, `parse_loginusers` and low-level VDF parsing.
- `src/tui.rs` — `App`, `TerminalGuard`, key handling, filtering, toast/error messages, ANSI rendering.
- `tests/cli.rs` — real-binary integration tests and reusable `Fixture`/helper utilities.
- `Cargo.toml` / `Cargo.lock` — package metadata, dependencies, release profile; lockfile is committed.
- `.gitignore` — ignores `/target` only.

## Runtime/Tooling Preferences

- **Rust:** edition 2024, requiring Rust 1.85 or newer. Local builds use the stable toolchain.
- **Platform:** Linux/Unix-oriented. Code and tests use `std::os::unix` APIs, symlinks, permissions, `/proc/<pid>/exe` and `/proc/<pid>/environ`; integration tests additionally invoke `bash` and `head`. Do not assume Windows support.
- **Package/build tooling:** Cargo with crates.io dependencies. Keep `Cargo.lock` committed. No custom `build.rs`, feature flags, `.cargo/config.toml`, rustfmt/clippy config, or toolchain file exists.
- **Release profile:** `panic = "abort"`, `lto = true`, `codegen-units = 1`, `opt-level = 3`, `strip = true` — release builds optimize size/performance at the cost of slower compile time and no unwind/debug symbols.
- **Runtime behavior:** synchronous, single-process CLI/TUI; no daemon, network calls, or persistent database. Steam integration is local filesystem/process based, with `FAKEHOME` and isolated `HOME`/`XDG_*` values useful for testing.
- **Documentation:** there is no README/docs tree. `src/main.rs`'s `USAGE` text and this `AGENTS.md` are the authoritative operational references; update usage text when adding or changing CLI flags/subcommands.

## Testing & QA

- **Framework:** Rust built-in `#[test]` harness via `cargo test`; no dev-dependencies, test runners, coverage tooling, CI, or coverage thresholds.
- **Layout:** 46 total tests: inline unit suites in `src/library.rs` (10), `src/steam.rs` (13), `src/tui.rs` (4), `src/vdf.rs` (10), plus 9 end-to-end tests in `tests/cli.rs`.
- **What to test:** domain logic and edge cases in module unit tests; user-visible CLI behavior in `tests/cli.rs` using `env!("CARGO_BIN_EXE_stome")`. Tests pin exact JSON/human output, error prefixes, exit codes, JSON control escaping, account/appid validation, login/launch argument forwarding, pipe-closed handling, and TTY/root boundaries. Update affected assertions when intentionally changing those contracts.
- **Isolation requirements:** create per-test temp directories (unique pid/counter/time names) with recursive `Drop` cleanup; use local `TempDir`/`Fixture` helpers and isolated env structs. Tests that spawn fake Steam clients must clean up process groups/children and poll `/proc` or logs with bounded deadlines rather than fixed sleeps.
- **Platform assumptions:** permission-based tests expect normal non-root user semantics; `/proc` parsing, `bash`/`head` pipeline tests, and `chmod`/symlink behavior are Unix-only. Do not add tests requiring a real Steam installation or network access.
