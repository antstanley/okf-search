# Development Guidelines

**Status:** Draft · **Date:** 2026-12-05 · **Owner:** Ant Stanley · **Scope:** Repo-wide

These are the rules of the road for everyone — humans and agents — writing code in `okf-search`. They codify the five pillars of the repository's engineering discipline: **Tiger Style** defensive coding, strict **Rust** and **TypeScript** language conventions, **jujutsu (`jj`)** version control, explicit resource limits, and rigorous verification.

The discipline on this page is adopted policy for the repository. Because `okf-search` is currently a greenfield workspace with no source code, hooks, or CI workflows checked in yet, unwired enforcement mechanisms are tracked separately in [Assumptions and open questions](#assumptions-and-open-questions) rather than claimed as active gates.

---

## Toolchain

The table below records the adopted toolchain baseline. None of these configuration files or wrappers exist in the working tree yet; bootstrapping them is the first implementation step.

| Tool | Version / channel | Branch status | Notes |
|---|---|---|---|
| Rust | stable, pinned (edition 2024) | Adopted — not yet initialized | Pinned in `rust-toolchain.toml` with `wasm32-unknown-unknown` target |
| rustfmt | default channel | Adopted — not yet initialized | `rustfmt.toml` (`edition = "2024"`, `max_width = 100`) |
| clippy | default channel | Adopted — not yet initialized | `--all-targets --all-features -D warnings` with workspace Tiger-style lints |
| Rust test runner | `cargo-nextest` (+ `cargo test --doc`) | Adopted — not yet initialized | Standard runner for all Rust unit, integration, conformance, and `proptest` suites |
| Rust benchmarker | `criterion` | Adopted — not yet initialized | Sole sanctioned latency/performance measurement tool (`crates/bench` + `benches/`) |
| WASM builder | `wasm-pack` or `wasm-bindgen-cli` | Adopted — not yet initialized | Builds `crates/wasm` for pure-ESM Node.js and Web |
| TypeScript | 5.x (strict mode, pure ESM) | Adopted — not yet initialized | `strict`, `noUncheckedIndexedAccess`, `exactOptionalPropertyTypes` |
| Node.js | 22 LTS | Adopted — not yet initialized | Runs Vite+ tooling, Node WASM tests, and Playwright browser tests |
| TS unified toolchain | Vite+ (`vp`: Oxlint, Oxfmt, Vitest, Rolldown, `vp pack`) | Adopted — not yet initialized | Single `vite.config.ts` (`vp check`, `vp test`, `vp pack`) |
| TS dead-code analyzer | `knip` (`knip --strict`) | Adopted — not yet initialized | Enforces zero unused files, exports, or dependencies |
| TS schema validator | `valibot` | Adopted — not yet initialized | Runtime boundary validation against `canonical-types.schema.json` |
| TS browser test runner | Vitest Browser Mode (Playwright) | Adopted — not yet initialized | Runs via `vp test` against real browser WebAssembly execution |
| Version control | `jj` (jujutsu) | Active (colocated Git backend) | Sole VCS front end on top of Git backend |
| Coding style | Tiger Style | Adopted policy | Safety > performance > developer experience |

---

## Tiger Style — the pervasive style

This project adopts **Tiger Style** as its pervasive coding style. This is not a recommendation; it is the default. Deviations require a written reason in the change description.

The short form: **be defensive and validate everything**. Assume any input you did not produce is wrong. Assume any invariant you did not assert can be violated. Make every limit explicit, every error handled, every assumption checked.

The design priorities — **safety, performance, developer experience, in that order** — apply throughout. When they conflict, safety wins.

Load-bearing principles:

- **Zero technical debt.** Do it right the first time. Shipping a sound foundation is the only sustainable rate of progress.
- **Simple, explicit control flow.** No unbounded recursion (use iteration with an explicit bound). No clever combinators that hide branches. Linear flow over chains that obscure non-trivial control structure.
- **Limits on everything.** Every loop, queue, cache, traversal, parser stack, decompressed frame, and serialized payload has an explicit, declared upper bound. An unbounded loop is bounded by an assertion on an invariant in its body.
- **Assertions are first-class code.** They detect programmer errors. The only correct response to a violated assertion is to crash. Aim for an average of at least two assertions per non-trivial function — preconditions, postconditions, invariants.
- **Always say *why*.** Comments and commit descriptions explain the rationale, not the action. The action is in the code.

---

## Defensive coding and assertions

### Where to validate

Validate at every boundary where data crosses from a place you do not control into one you do.

| Boundary | What to validate | How |
|---|---|---|
| CLI flags / Rust direct struct input → core | Query byte lengths, term counts, limits, globs, bundle keys, paths | Revalidate all requests at execution time (including deserialized or directly constructed structs) |
| JS / TS caller → WASM boundary | Argument shapes, option enums, UTF-8 text bounds, snapshot/shard byte limits | `valibot` schema validation in `packages/okf-search-wasm` against `canonical-types.schema.json` plus defensive revalidation inside `crates/wasm` |
| Adapter → core | Domain invariants, normalized paths, half-open UTF-8 byte spans | Assert preconditions at the top of every core function |
| Core → adapter | Adapter contract (non-overlapping spans, valid hashes, bounded record counts) | Assert the shape of what the adapter returns |
| Disk / snapshot read | Checksums, format versions, frame sizes, record offsets, counts, nesting | Verify BLAKE3 hashes and bounds before allocation or deserialization; pair every read check with its write site |
| Corpus Markdown / OKF-YAML input | Untrusted bytes, BOM/CRLF, malformed YAML, path traversal, symlinks | Treat all bundle documents as untrusted data; quarantine or emit diagnostics without panicking |

### Assertions in Rust

- Use `assert!`, `debug_assert!`, and `assert_eq!` liberally in core code. Production builds keep `assert!` enabled — never hide invariant checks behind debug-only flags.
- **Average two or more assertions per non-trivial function** in `core`, `parser`, and `store`: preconditions on entry, postconditions on exit, invariants in the middle. `assert!(true)` does not count.
- **Pair assertions.** For every property worth enforcing, enforce it across at least two independent paths — for example, assert span ordering and hash integrity when writing a pack or snapshot and re-verify on read.
- **Assert positive and negative space** — what you expect, and what you reject. The boundary between valid and invalid inputs is where bugs hide.
- **Compile-time assertions** for limit ordering and layout invariants: `const { assert!(DEFAULT_LIMIT <= LIMIT_CEILING) };`.
- **Split compound assertions.** `assert!(a); assert!(b);` over `assert!(a && b);` so a failure names the exact broken condition.
- **No `unwrap()` / `expect()` in production paths.** Enforced via workspace Clippy `deny`. Tests may use them via `clippy.toml`.
- **No `panic!` for control flow.** Panics signal programmer bugs only; untrusted input or I/O failures always return `Result::Err`.

### Assertions in TypeScript

- Use a small `invariant(condition, message)` helper that throws on a false condition, matching Rust `assert!`. A separate `assertNever(x: never)` enforces exhaustive `switch` over discriminated unions.
- Maintain assertion density in non-trivial wrapper logic: validate preconditions on entry and postconditions on decoded WASM responses.
- Validate all inbound JS options and decoded boundary objects with `valibot` schemas matching `canonical-types.schema.json`. Never cast untrusted objects with `as Foo`.

### Errors are data, not exceptions

- Every error is a typed value with a stable reason. Boundary layers map errors into `ErrorEnvelope` codes that survive upgrades.
- **Every error is handled or explicitly propagated.** Swallowing an error (`let _ = ...` on a fallible state transition) is a bug unless accompanied by a comment justifying best-effort cleanup (such as reclaiming a temporary directory).
- **Retry policies are explicit and bounded** — fixed maximum attempts (for example, pointer-selection retry loops bounded to 8 attempts).
- **Never log corpus contents or secrets.** Error messages identify paths, keys, and rule names without dumping raw document text.

### Make invalid states unrepresentable

- Use tagged newtypes (`BundleKey`, `ConceptId`, `SectionId`, `ContentHash`, `SourceSpan`) so wrong-kind identifiers fail at compile time.
- Model finite states with enums and tagged unions (`DeclaredTrustTier`, `ContentStaleness`, `SourceVerification`, `TargetState`), matched exhaustively with no wildcard fallthrough.
- Represent counts with explicit precision (`Exact(u64)`, `AtLeast(u64)`, `Unknown`) rather than overloading zero or optional integers to mean both "none" and "truncated".

---

## Limits and bounds

Every limit is **declared as a named constant**, named with its units, and referenced everywhere it applies. No magic numbers.

The *existence* of limits is a repo-wide invariant; concrete defaults and hard ceilings are product concerns defined in the per-package specification. Each limit names the domain it bounds — serialized response bytes, query bytes and term count, document size, corpus file/entry counts, traversal hops/nodes/edges, source opens/bytes, metadata value count/depth, parser nesting, decompression size, and snapshot byte size.

Reaching a limit is an **observable event**: emit a structured `Truncation` notice (or typed error for hard input/budget violations) naming which bound fired. A cap fires only when items or work are actually omitted, never when a count merely equals the threshold. Reaching a hard limit never silently drops data or produces inconsistent internal references.

---

## Version control: jujutsu

### Shared rules

- **Commits are small and well-described.** One coherent change per commit. Squash noise before pushing.
- **Empty commit descriptions are not accepted.** Describe the *why* before pushing.
- **Conventional Commits** for the subject line: `type(scope): subject`, types from the standard set (`feat`, `fix`, `docs`, `chore`, `refactor`, `test`, `build`, `ci`, `perf`, `style`).
- **Branch model.** `main` stays releasable. Feature work happens on named bookmarks; pull requests target `main`.
- **Do not rewrite published history** unless the change is yours and unmerged. Call out any required force-push explicitly.
- **Destructive operations need explicit confirmation** — history rewrites, bookmark deletion, abandoning work, force-fetches — even when they look like the cleanest path.

### Jujutsu workflow

- **`jj` is the sole version-control front end.** Do not run `git commit`, `git add`, or `git status` against a `jj` working copy.
- **Describe before pushing.** `jj describe` sets the *why*; never push an undescribed revision.
- **Feature work happens on named bookmarks** (`jj bookmark create feat/x`); push changes with `jj git push`.
- **Resolve conflicts in `jj`** (`jj resolve`), never by hand-editing conflict markers outside `jj`.
- **Destructive `jj` operations need explicit confirmation** — `jj abandon`, `jj op restore`, force-fetches, bookmark deletion.
- The `.jj/` directory is local and never committed.

---

## Rust conventions

### Formatting and linting

- `cargo fmt --all --check` passes before commit.
- `cargo clippy --workspace --all-targets --all-features -- -D warnings` passes before commit.
- `cargo clippy --target wasm32-unknown-unknown -p okf-search-wasm -- -D warnings` passes before commit.
- `clippy.toml` and `[workspace.lints]` enforce pedantic and Tiger-style lints; every `#[allow(...)]` carries an inline comment explaining why.

### Code style

- **Hard limit: 70 lines per function.** Split longer functions into pure helpers and keep control flow in the parent ("push `if`s up, push `for`s down").
- **Hard limit: 100 columns per line**, enforced by `rustfmt`.
- **Modules over large files.** Prefer focused modules; a 1,000-line `.rs` file is a split signal.
- **No business logic in `main.rs` or WASM glue.** Driving adapters parse, validate, call core or facade functions, and serialize results.
- **No unbounded recursion.** Use explicit stacks or iteration with a named depth constant (such as frontmatter nesting depth or heading depth).
- **Explicit fixed-width integers** (`u32`, `u64`, `i64`) across all serialized, persisted, and WASM-facing structs. Avoid `usize` in wire or disk formats.
- **Checked arithmetic.** `arithmetic_side_effects = "deny"` and `integer_division = "deny"` prevent silent overflow and divide-by-zero; use `checked_*` or `saturating_*` explicitly.
- **Errors are `Result`** with one `Error` enum per crate (`thiserror`); `core` never sees third-party or OS error types.
- **No `unsafe`.** `#![forbid(unsafe_code)]` holds across every workspace crate.
- **`#[must_use]`** on `Result`-returning helpers, pure functions, and builders.
- **Simpler return types win:** `()` > `bool` > integer > `Option<T>` > `Result<T, E>`. Prefer explicit `match` over nested `.map().and_then().ok_or()` chains that obscure branching.
- **Pass structs larger than 16 bytes by reference** unless transferring ownership.
- **State invariants positively:** `if index < length` over `if index >= length` for the valid branch.
- **Comments explain *why*,** in full sentences.

### Naming

- `snake_case` for functions, variables, modules, and files; `CamelCase` for types and traits; `SCREAMING_SNAKE_CASE` for constants.
- **Acronyms in proper case** inside `CamelCase` identifiers: `OkfDocument`, `JsonEnvelope`, not `OKFDocument`.
- **Units last in identifiers**, descending significance: `response_bytes_max`, `source_reads_max`, `latency_ms_max`.
- **Same-length names for paired concepts:** `source` / `target`, `start` / `end`, `before` / `after`.
- **No opaque abbreviations** beyond standard short names (`id`, `ctx`, `cfg`, loop counters).

### Testing

- Run all Rust test suites with `cargo nextest run --workspace` (plus `cargo test --doc --workspace` for doctests, which `nextest` does not execute).
- **Test pyramid:**
  - In-module unit tests for pure parsing, resolution, scoring, and packing logic.
  - Integration and conformance tests in `tests/` verifying `core` against both `MemoryStore` and `NativeStore`, plus differential tests against pinned `tree-sitter-okf` fixtures.
  - CLI contract tests exercising stdout JSON envelopes, stderr diagnostics, and exit codes.
  - Clean-rebuild parity tests verifying incremental `sync` and document mutations equal a clean rebuild and snapshot reopen.
- **Positive and negative space.** Pair every valid case with adjacent invalid cases (malformed YAML, traversal escapes, symlinks, truncated snapshots, oversized queries).
- **Boundary testing.** Test limit minus one, at limit, and limit plus one for every named bound.
- **Property tests (`proptest`)** for the pure-Rust OKF parser (no panics, lossless byte spans, CRLF/BOM handling), path normalization, and payload trimming.
- **Determinism.** Inject `Clock` fakes; never depend on wall-clock time or unseeded randomness in tests.
- **Benchmarking rule.** Always use **Criterion** (`cargo bench`) for performance measurements, with separate `CARGO_TARGET_DIR` per revision and shared `CRITERION_HOME`. Never cite ad-hoc `Instant::now()` probes or shell timings as performance evidence.

### Documentation

- Every public item in library crates carries a doc comment (`missing_docs = "warn"`).
- Every crate's `lib.rs` documents its role, the ports it depends on or implements, and its public surface.
- No bare `// TODO` without an owner and tracking reference.

---

## TypeScript conventions

Applies to `packages/okf-search-wasm` (the thin universal pure-ESM Node.js + Web wrapper published as `okf-search-wasm` on npm).

### Formatting, linting, and dead-code analysis

- Vite+ (`vp check`) owns formatting (`Oxfmt`, 100-column line width), linting (`Oxlint` with type-aware rules and warnings treated as errors), and TypeScript typechecking (`tsc --noEmit`).
- `knip --strict` passes cleanly before commit with zero unused files, exports, or dependencies.
- All configuration lives in `vite.config.ts` (Vite+), `tsconfig.json`, and `knip.json`.

### Code style

- **No `any`.** Use `unknown` with explicit narrowing or schema validation. Never use `as Foo` to trust unvalidated inputs or raw `JSON.parse` output.
- **Strict compiler settings:** `strict`, `noUncheckedIndexedAccess`, `exactOptionalPropertyTypes`.
- **Errors are values across boundaries.** Wrapper helpers either return typed result/error shapes or throw a dedicated `OkfSearchError` carrying the canonical `ErrorEnvelope` (`code`, `message`, `details`) without losing structured error codes.
- **Hard limits:** 70 lines per function, 100 columns per line.
- **Single source of truth for types.** Exported TypeScript interfaces mirror `canonical-types.schema.json`; never hand-invent undocumented fields.
- **Exhaustive unions.** Every `switch` over a discriminated union ends with `assertNever(value)`.
- **Explicit resource cleanup.** `OkfIndex` exposes `dispose()` and `[Symbol.dispose]()` so WASM linear memory is freed deterministically in Node.js and browsers.
- **Brace every block** unless it fits cleanly on one line; split compound conditions that test independent properties.
- **Comments explain *why*,** in full sentences.

### Naming

- `camelCase` for functions, methods, and variables; `PascalCase` for types, interfaces, and classes; `SCREAMING_SNAKE_CASE` for module-level constants.
- **Units last in identifiers:** `responseBytesMax`, `sourceBytesMax`.
- **Same-length paired names:** `source` / `target`, `before` / `after`.
- **Wire field preservation.** JSON payload objects crossing the WASM boundary preserve canonical `snake_case` field names matching `canonical-types.schema.json` directly with zero key translation.

### Testing

- Run TypeScript and WASM integration suites via `vp test` (Vitest) covering both Node.js and **Vitest Browser Mode** (Playwright) for real browser WebAssembly, parallel sharded fetch, and Worker verification.
- Test positive and negative space: valid single-file and sharded snapshots, corrupted bytes, truncated shards, oversized inputs, disposed-handle use-after-free rejection, and Node vs Web initialization paths.
- Inject deterministic `as_of` timestamps into all staleness tests; zero wall-clock dependence.

### Documentation

- Every public export in `packages/okf-search-wasm` carries JSDoc matching the canonical spec.
- Entry modules (`src/index.ts`, `src/node.ts`) document environment requirements (Web vs Node.js), Worker/Service Worker wrapping guidance, and disposal semantics.

---

## Repository hygiene

- **`.specs/`** is the canonical home for specifications, schemas, and design decisions.
- **Local untracked artifacts** (`.okf-search/`, build caches, `target/`, `node_modules/`, `pkg/`) stay ignored; never commit local index stores or machine-specific paths.
- **Generated bindings** (`wasm-bindgen` output or schema-derived types) follow a deterministic build command so drift is detectable in CI.
- **Fixture provenance.** Any OKF corpus or `tree-sitter-okf` helper fixture checked into `fixtures/` records its pinned upstream commit, SHA-256 hash, and license in a lock file.

---

## Guidelines for AI agents

These emphasize failure modes where agents commonly slip:

1. **Tiger Style applies to every edit.** Defensive validation, checked arithmetic, and explicit limits are mandatory even on small changes.
2. **Add assertions as you go.** Every non-trivial function touched leaves with at least two meaningful assertions.
3. **No silent error swallowing.** Handle or propagate every `Result`; match every enum exhaustively.
4. **Stay inside the hexagon.** Never add `std::fs`, `zstd`, or `SystemTime::now()` to `okf-search-core` or `okf-search-parser`; define or use a port instead.
5. **Preserve WASM compilation on every core/parser change.** Verify `wasm32-unknown-unknown` builds whenever `types`, `core`, `parser`, or `wasm` changes.
6. **Do not invent fields** absent from `canonical-types.schema.json`. Update the spec and schema first (or via a change spec).
7. **Run tests before claiming complete.** Report exact commands and observed results; "compiles" is not "works".
8. **Test positive and negative space together.** Every new validation or limit ships with tests below, at, and above the boundary.
9. **Use Criterion exclusively for performance claims.** Never report `Instant::now()` probes or wall-clock shell timings as benchmark evidence.
10. **No comments paraphrasing code.** Explain *why* in full sentences.
11. **Do not run destructive `jj` operations without explicit confirmation.**
12. **Do not skip hooks or lint gates** once configured; fix the underlying issue.

---

## Definition of done

A change is done when:

- Behavior is exercised by automated tests covering both positive and negative space, including boundary values for any new limit.
- Every new or touched non-trivial function carries at least two meaningful assertions and obeys the 70-line function bound.
- Every new bound is declared as a named constant with units.
- Domain or wire changes are reflected in `canonical-types.schema.json` and the affected spec pages.
- `cargo fmt --all --check`, `cargo clippy --workspace --all-targets --all-features -- -D warnings`, `cargo clippy --target wasm32-unknown-unknown -p okf-search-wasm -- -D warnings`, `cargo nextest run --workspace`, and `cargo test --doc --workspace` pass locally.
- For TypeScript or WASM changes, `vp check`, `knip --strict`, and `vp test` (Node.js + Vitest Browser Mode) pass locally.
- The `jj` revision description states the *why* using Conventional Commits and notes any architectural impact.

---

## Assumptions and open questions

**Assumptions**

- Contributors have Rust stable (with `wasm32-unknown-unknown`), `cargo-nextest`, `jj`, Node.js 22 LTS, and Vite+ (`vp`) installed locally.
- The repository operates `jj` colocated with a Git backend for hosting and CI integration.

**Decisions**

- *Coding style.* **Tiger Style.** Chosen to prioritize safety, explicit bounds, and honest failure reporting over permissive shortcuts.
- *Languages.* **Rust (primary) and TypeScript (WASM wrapper).** Core, parser, native store, CLI, and WASM bindings are Rust; the thin universal Node.js + Web SDK (`okf-search-wasm`) is pure-ESM TypeScript.
- *Version control.* **Jujutsu (`jj`) without duplicated git guidelines.** Adopted as the sole contributor workflow to prevent working-copy/index mismatches.
- *Rust test runner.* **`cargo-nextest` for all Rust testing (plus `cargo test --doc` for doctests).** Process-per-test isolation and faster parallel runs improve feedback loops across large conformance and property suites.
- *TypeScript stack.* **Vite+ (`vp`) plus `knip --strict` and `valibot`, with Vitest Browser Mode.** Consolidates Oxlint, Oxfmt, typecheck, Vitest, Rolldown, and library packaging under one configuration while catching dead exports and exercising real browser WebAssembly execution.
- *Wire field casing.* **Canonical `snake_case` across Rust, CLI JSON, and TypeScript.** Eliminates translation layers and guarantees one-to-one parity with `canonical-types.schema.json`.
- *CI matrix and local gate.* **GitHub Actions on `ubuntu-latest` and `macos-latest` (Rust stable + `wasm32-unknown-unknown`, `cargo-nextest`, Node 22 LTS, `vp check`, `knip --strict`, `vp test` with Playwright Browser Mode) plus a checked-in `scripts/pre-push` script.** Covers both Linux and Apple Silicon/macOS durability and browser WASM paths.
- *Benchmarking discipline.* **Criterion only with isolated target directories per revision.** Ensures performance claims are statistically grounded and immune to Cargo build-cache artifacts.

**Open questions**

- *Greenfield CI and hook bootstrap.* Neither `.github/workflows/ci.yml` nor `scripts/pre-push` exists yet on this pre-code branch — should both be created in the initial workspace-scaffolding commit before adding crate logic?
