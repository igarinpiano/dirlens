# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## What this is

dirlens is a single-binary Rust CLI that replaces repeated `ls`/`find`/`tree`/`grep` calls when
exploring a codebase. It prints a directory tree annotated with file sizes, exact BPE token counts,
last-commit info, git status marks, TODO/FIXME, missing-test detection, entry-point candidates,
function/class outlines, import dependency graphs, and config-file detection — all from one
invocation. It also runs as an MCP server (`--mcp`) exposing the same analysis as 9 tools.

`main` is the **Rust implementation** (v1.2.x; the current version is `workspace.package.version`
in `rust/Cargo.toml`). The `python` branch holds the legacy Python implementation (v1.0.x) that the
golden tests check byte-compatibility against. The `swift` branch is an unrelated experimental port.

## Build

```bash
cd rust && cargo build --release      # release binary: rust/target/release/dirlens
cd rust && cargo build -p dirlens     # debug CLI (what golden tests / CI use)
cd rust && cargo build -p dirlens-wasm --target wasm32-unknown-unknown   # wasm bit-rot check
```

The Cargo workspace is `rust/` (not the repo root): three crates sharing one
`workspace.package.version`. **Bump that version for every release** (then build so `Cargo.lock`
follows; see the `chore: bump version to vX.Y.Z` commits). The separate
`dirlens-core = { …, version = "1" }` line under `[workspace.dependencies]` is a major-version
requirement and only changes on a 2.0-style major bump.

## Tests

```bash
cd rust && cargo test --workspace                       # unit + integration tests (all crates)
cd rust && cargo test -p dirlens-core fmt::tests::name  # a single test
cd rust && cargo test -p dirlens --test mcp_e2e         # real `dirlens --mcp` process over stdio
cd rust && cargo test -p dirlens --test cli_regressions # real binary, BUG_REPORT regressions
node --test rust/npm/launcher.test.js                   # npm launcher (glibc/musl selection, errors)

# Golden tests (Python, from the repo root, against a built binary):
python3 tests/golden/run.py verify --bin rust/target/debug/dirlens   # snapshot check (90 cases)
python3 tests/golden/run.py record --bin rust/target/debug/dirlens   # re-record snapshots
python3 tests/golden/tier_check.py --bin rust/target/debug/dirlens   # gitignore tier1/tier3 adversarial check
python3 tests/golden/ast_check.py  --bin rust/target/debug/dirlens   # AST vs regex-fallback adversarial check

# Compat check against the legacy Python implementation (dirlens.py lives on the `python` branch only):
git show python:dirlens.py > /tmp/dirlens.py
python3 tests/golden/run.py live --bin rust/target/debug/dirlens --py /tmp/dirlens.py
python3 tests/golden/run.py verify --python --py /tmp/dirlens.py   # only DELTAS.md-tracked cases should FAIL
```

Where tests live: unit tests are `#[cfg(test)]` modules next to the code. CLI-level tests that
need the real binary go in `rust/crates/dirlens-cli/tests/`. Tests that need a controllable
filesystem or a capturing `ClipboardProvider` go in `dirlens-wasm`'s test module (it has the
in-memory `MemFs` and calls `dirlens_core::run` directly).

If output intentionally changes, add an entry to `tests/golden/DELTAS.md` (the ledger of deliberate
divergences from the Python reference) in the same change, then re-record snapshots.
`cargo clippy` reports many pre-existing `collapsible_if` warnings; CI does not run clippy or
rustfmt, so don't mass-reformat unrelated code.

### CI (`.github/workflows/rust-ci.yml`, on push to main, on PRs, and via `workflow_dispatch`)

`main`'s ruleset requires `test (macos-latest)`, `test (ubuntu-latest)`, `test (windows-latest)`
and `wasm`. PRs opened with `GITHUB_TOKEN` (e.g. publish-all's Homebrew `pr` mode) don't trigger
`pull_request` workflows, so that job dispatches `rust-ci` on its branch explicitly.

- `test` job on 9 runners (macOS arm64 + Intel, Windows x64 + arm64, Ubuntu latest/26.04/24.04
  and arm64 26.04/24.04): `cargo test --workspace`, golden verify (full on macOS, which is
  authoritative for snapshots; Linux skips `gitignored`/`basic`; Windows skips golden verify),
  tier check (non-Windows), AST check, a flag/subcommand smoke run, a persistent-cache
  correctness check, npm launcher tests (plus, on ubuntu-latest, a `node:22-alpine` container run
  that checks the glibc-only-on-musl error message), and stress tests (10k-file tree, deep nesting, non-UTF-8 names, FIFOs,
  `DIRLENS_MAX_FILE_BYTES` fallback).
- `wasm` job: wasm32 build plus `cargo test -p dirlens-wasm` (native smoke tests of the wasm
  entry point; no golden coverage).

## Architecture

### Crate split (`rust/crates/`)

- **`dirlens-core`** — all analysis logic. Never touches `std::fs`/`std::process`/`std::thread`
  directly (except the `parallel`-gated `warm.rs`); all I/O goes through the `FsProvider` /
  `GitProvider` / `ClipboardProvider` / `CacheProvider` traits (`provider.rs`), so the same engine
  runs natively and on wasm32. It must not install global process state: e.g. the panic hook that
  silences the known tiktoken-rs BPE panic is opt-in via
  `analysis::text_metrics::install_quiet_bpe_panic_hook()`, called by the CLI binary.
- **`dirlens-cli`** — the `dirlens` binary: clap parsing (`main.rs`), std trait impls
  (`providers.rs`), the MCP server (`mcp.rs`), the TUI (`tui.rs`, ratatui), config files
  (`config.rs`), the `DIRLENS_*` env overlay shared by CLI and MCP (`envcfg.rs`), memory-based
  read-limit detection (`sysmem.rs`), the persistent token cache (`cache.rs`,
  `$XDG_CACHE_HOME/dirlens/` or `~/.cache/dirlens/`, atomic per-process tmp + rename), and the
  stderr spinner (`spinner.rs`).
- **`dirlens-wasm`** — wasm32 bindings. The host supplies the whole tree as a JSON manifest
  (path + content + mtime); `MemFs` implements `FsProvider` over it. `GitProvider` is always
  `NoGit`, so gitignore degrades to the builtin matcher and `-H`/`--status`/`--since`/`--api-diff`
  are unavailable. Native-only tree-sitter languages and the `parallel` feature are excluded.

### Core control flow

`Args` (raw flags, shared by CLI/MCP/wasm) → `Args::merge_aliases()` expands bundles like
`--agent`/`--ai`/`-A` (MCP's `run_dirlens` must call it too) → `run::prepare()` resolves the path
and builds `Cfg` via `Cfg::from_args()` (`cfg.rs`) → the CLI/MCP apply `envcfg::apply()` →
`run::execute()` (`run.rs`) orchestrates: `--check` exits first, then gitignore tiers, git
status/since, the flat modes in `modes.rs` (`--compare`/`--dupes`/`--top`), `build_project_index()`
(`analysis/index.rs`, the largest file), `--estimate`, the per-file report modes in `report.rs`
(`--stdin`/`--focus`/`--pack`/mermaid/dot/csv/`--api-diff`), then JSON / HTML / text rendering
(`render_json.rs` / `render_html.rs` / `render_text.rs`) and the `--budget` fitting ladder
(depth → outline → annotations → trimming tree lines). Callers only write
`RunResult.stdout`/`stderr`/`html_file`; the core never does output I/O itself.

`Session` (`session.rs`) memoizes directory sizes, gitignore patterns, and "heavy extras"
(tokens/lines/outline/todos). On native builds `warm.rs` pre-warms them in parallel: the CLI warms
all directory sizes before `execute()` (skipped via `warm::dir_sizes_needed()` for modes that never
print sizes, e.g. `--check`), and `execute()` warms heavy extras before full-tree renders. Output
must be byte-identical with or without prewarming — it is purely a speed optimization, so any new
traversal rule (e.g. following symlinked dirs under `-l`) must be mirrored in `warm.rs`.

### Tiered analysis (best-effort → documented degradation)

Every "smart" feature tries a best tier and falls back when unavailable; the tier that actually
ran is reported (`--check`, or `capabilities`/`outline_method`/`tokens_estimated` in `--json`):

| Feature | Best tier | Fallback |
|---|---|---|
| `.gitignore` (`-G`) | `git check-ignore` (exact) | builtin matcher (approximate; always used by `--compare`, per tree) |
| Tokens (`-T`) | BPE o200k_base via tiktoken-rs | char-count heuristic (also per file above the read limit) |
| Outline (`-O`/`-A`) | per-language AST (rustpython/oxc/syn/tree-sitter) | regex extraction |
| Imports (`-M`/`--focus`) | AST + manifest resolution (tsconfig paths, go.mod, Cargo workspaces, …) | regex + relative paths |

The per-file read limit is 5 MB, raised automatically to 15/30/50/80 MB by host memory
(`sysmem.rs`). `DIRLENS_MAX_FILE_BYTES` overrides it; invalid values warn and fall back to the
automatic limit. Binary-extension files are content-sniffed (NUL-free valid UTF-8 → text) except in
compat mode.

### i18n

Output is English by default. `i18n.rs` holds every user-facing string keyed by `Lang` (`En`/`Ja`).
`--lang ja` / `DIRLENS_LANG=ja` / config `lang = "ja"` switch it. `DIRLENS_COMPAT=python` forces
`Ja` plus the full legacy tier set (builtin gitignore, regex outline, heuristic tokens, fixed 5 MB
limit, no notes/`schema_version`/capabilities) — used only for golden `live`/`verify --python`.
Code checks `cfg.suppress_notes` to keep compat-mode output byte-identical.

### Config layering

Native CLI only: global `$XDG_CONFIG_HOME/dirlens/config.toml` (or `~/.config/dirlens/config.toml`),
then the nearest project `.dirlens.toml` walking up from the canonicalized target, then CLI flags.
`[presets]` are only read from the *global* config (a project file inside the scanned tree could
otherwise inject flags such as `-C`); project presets are ignored with a warning.
`DIRLENS_CONFIG=off` / `--no-config` / `DIRLENS_COMPAT=python` skip config loading entirely.

### MCP server (`--mcp`)

Hand-rolled JSON-RPC 2.0 over stdio in `mcp.rs` (no MCP crate): `initialize` / `tools/list` /
`tools/call` / `ping`, exposing `analyze`, `tree`, `outline`, `imports`, `focus`, `todos`, `since`,
`history`, `api_diff`. It runs in the same binary, so `DIRLENS_*` env vars and the on-disk token
cache are shared — but GUI-launched MCP hosts often don't inherit shell-exported env vars.
`analyze(estimate)` assumes a 25,000-token host cap (or `MAX_MCP_OUTPUT_TOKENS`) and reports it
even when the call errors.

### Determinism (golden tests)

`tests/golden/` fixtures are rebuilt fresh on every run (`fixtures.py`) and are bit-for-bit
reproducible: bucketed mtimes, fixed git timestamps, `GIT_CEILING_DIRECTORIES`, PATH shims, etc.
Read the header comments in `run.py`/`fixtures.py` before changing fixture generation.

## Packaging and release

All release workflows are manual (`workflow_dispatch`) and share
`.github/workflows/reusable-build-matrix.yml`, which builds 14 targets: native runners for macOS
(arm64, Intel on `macos-26-intel`) and Windows (x64, arm64, i686), and `cross` (Docker, old glibc)
for every Linux target, including x86_64/aarch64 glibc. A "Check glibc floor" step fails the build
if any `*-linux-gnu` binary needs GLIBC > 2.28 — don't move glibc builds back to native
`ubuntu-*` runners (v1.2.20–v1.2.22 shipped GLIBC_2.39 binaries that way).

| Workflow | What it does |
|---|---|
| `rust-release.yml` | Build → assemble npm packages (artifact only) → **draft** GitHub Release with archives |
| `github-releases-publish.yml` | Build → GitHub Release published immediately |
| `npm-publish.yml` | Build → npm (wrapper `dirlens` + `dirlens-bin-*`, OIDC trusted publishing) |
| `publish-all.yml` | GitHub Release → npm → crates.io (`dirlens-core` then `dirlens`) → Homebrew formula update (`push`/`pr`/`skip`), each stage gated on the previous |
| `pypi-publish.yml` | maturin wheels (Linux via `--zig`, manylinux_2_28); whether PyPI is used is undecided |

Release flow: bump `workspace.package.version` on a PR, merge to `main`, then run the workflow from
`main` with the matching `version` input (`gh workflow run rust-release.yml -f version=X.Y.Z`).
Tags are created by `gh release create` at the selected ref. npm packaging lives in `rust/npm/`
(`assemble.py` target table, `launcher.js` glibc/musl selection); the Homebrew formula is in
`packaging/homebrew/` and is updated by `publish-all` after a release. Only run release workflows
when the owner explicitly asks; prefer the draft (`rust-release.yml`) so they can review first.

## Notes for editing

- `main` is protected by a ruleset requiring PRs; work on a branch (prior ones use `claude/…`).
- `AGENT_RULE.md` / `AGENT_RULE_STRICT.md` / `AGENT_RULE_MCP.md` are copy-paste instruction
  templates for *other* projects' `CLAUDE.md`/`.cursorrules`, not docs for this repo — but keep
  their factual claims in sync when behavior changes.
- README.md and README_ja.md are kept at parity; output examples in them should be real output
  (regenerate rather than hand-write).
- `BUG_REPORT.md` (referenced by the `cli_regressions` tests) is a maintainer's local, untracked
  working note — it is not in the repo; the tests themselves describe each regression.
- Directory `size`/`size_human` is always raw disk usage and deliberately ignores `-G` (matches
  `du`; documented in README). That is also why the size prewarm cannot prune gitignored subtrees.
