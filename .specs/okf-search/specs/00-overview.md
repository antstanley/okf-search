# okf-search — Design Overview

**Status:** Draft · **Date:** 2026-12-05 · **Owner:** Ant Stanley · **Scope:** okf-search

`okf-search` is a standalone, embeddable search library for Open Knowledge Format (OKF v0.2) bundles built in Rust with hexagonal architecture. It creates, incrementally updates, exports, and searches OKF indexes through three driving surfaces over one pure-Rust core: an in-process Rust crate, a local CLI binary, and a WebAssembly package usable in both Node.js and Web browsers.

This document is the entry point for the `okf-search` specification set. It states the problem, goals, non-goals, system shape, detail-page index, and implementation status. Repo-wide architecture and coding rules live in [architecture-principles.md](../../architecture-principles.md) and [development-guidelines.md](../../development-guidelines.md).

---

## Problem

`graph-search` proved that structured OKF extraction, path-based resolution, bounded evidence assembly, and incremental generation storage improve knowledge retrieval over plain Markdown search. However, `graph-search`'s OKF capability is coupled to a multi-language code-search domain model, heuristic `index.md` bundle discovery, string-flattened frontmatter, C-based tree-sitter grammars across eight languages, and POSIX-only disk storage.

Applications that work specifically with OKF knowledge bundles — embedded Rust services, local developer tools, Node.js backends, and browser clients — need an OKF-native engine that models concepts, sections, structured frontmatter, per-claim citations, trust metadata, and authored relationships directly, without pulling code parsers or breaking on `wasm32-unknown-unknown`.

---

## Goals

1. **OKF-native indexing and mutation.** Register one or more explicit OKF bundles (with or without `index.md`), index them from a local filesystem or direct in-memory document mutations (`upsert`, `remove`, `replace_bundle`), and keep derived graph and retrieval indexes incrementally synchronized.
2. **Source-verifiable retrieval and attribution.** Answer `lookup`, `search` (`auto`, `terms`, `phrase`, `near`, `literal`), `relations`, `read`, `status`, and `diagnostics` queries with bounded excerpts, heading/table/fence context, and joined per-claim source citations under a strict 64 KiB serialized payload budget.
3. **Honest provenance and orthogonal metadata.** Report declared trust tier, content lifecycle status, content staleness at a pinned `as_of` timestamp, index freshness, source hash verification, admission coverage, and resource truncations as distinct fields without fabricating verification or silent fallback matches.
4. **Hexagonal Rust architecture.** Isolate all OKF semantics, indexing, retrieval, evidence packing, and snapshot encoding in a pure-Rust core behind vendor-free ports so adapters (parser, disk store, memory store, filesystem walker, CLI, WASM) remain independently testable and replaceable.
5. **Three equal delivery surfaces.** Ship an embeddable Rust library crate (`okf-search` on crates.io), a thin local CLI (`okf-search-cli`), and a universal pure-ESM Node.js + Web WASM package (`okf-search-wasm` on npm) sharing one pure-Rust `pulldown-cmark` + OKF-YAML parser, one canonical schema, and compressed single-file (`OSNP`) and hash-bucketed sharded (`OSNM`/`OSNS`) portable snapshots.

## Non-goals

- General-purpose source-code parsing, call graphs, package/import/type resolution, or LSP parity.
- Executing OKF computation contracts, SQL queries, scripts, executors, or attesters, or issuing/verifying cryptographic attestation receipts.
- Fetching remote URLs, cloning Git repositories, unpacking archives, or crawling external resources.
- Embeddings, vector/ANN indexes, neural reranking, LLM summarization, or multi-turn agent loops.
- Wikilinks (`[[...]]`), punctuation-inferred regex, fuzzy spelling correction, or prose-inferred ontologies beyond authored links and citations.
- Authoring, round-trip formatting, or modifying OKF bundle source files on disk.
- Running a background daemon, filesystem watcher, HTTP server, MCP server, distributed index, or tenant access-control boundary.

---

## System shape

```
  Rust Host App       Local Terminal         Node.js / Web App
  (in-process)        (human / agent)        (ESM TypeScript)
        │                    │                       │
        │                    ▼                       ▼
        │          ┌──────────────────┐    ┌──────────────────────────┐
        │          │  okf-search-cli  │    │ packages/okf-search-wasm │
        │          │  (thin client)   │    │ (TS wrapper + valibot)   │
        │          └────────┬─────────┘    └────────────┬─────────────┘
        ▼                   ▼                         ▼
  ┌──────────────────────────────────┐     ┌─────────────────────┐
  │      okf-search (Rust crate)     │     │   okf-search-wasm   │
  │  KnowledgeIndex · SearchService  │     │   (wasm-bindgen)    │
  └──────┬───────────────────┬───────┘     └─────┬─────────┬─────┘
         │                   │                   │         │
         ▼                   │                   │         │
  ┌─────────────────┐        ▼                   ▼         │
  │ okf-search-store│  ┌──────────────────────────────┐    │
  │ NativeStore +   │  │      okf-search-parser       │    │
  │ FsSourceProvider│  │  Pure-Rust OKF-YAML + GFM    │    │
  └────────┬────────┘  └──────────────┬───────────────┘    │
           │                          │                    │
           └────────────┬─────────────┴────────────────────┘
                        ▼
        ┌─────────────────────────────────────────────┐
        │               okf-search-core               │
        │  Ports · Projector · Reconcile · Resolver   │
        │  Metadata/Body Indexes · Evidence · Budget  │
        │              MemoryStore · Compressed Snapshots/Shards │
        └──────────────────────┬──────────────────────┘
                               ▼
        ┌─────────────────────────────────────────────┐
        │              okf-search-types               │
        │  Opaque IDs · Entities · Requests · Results │
        └─────────────────────────────────────────────┘
```

- **Driving adapters** (`okf-search`, `okf-search-cli`, `okf-search-wasm`, `packages/okf-search-wasm`) parse host inputs, wire concrete driven adapters behind core ports, invoke core operations, and render or return canonical envelopes.
- **`okf-search-core`** executes all OKF semantics synchronously with zero ambient I/O. It defines the `DocumentParser`, `IndexStore`, `IndexSnapshot`, `SourceProvider`, and `Clock` ports, owns the in-memory `MemoryStore` oracle, and encodes/decodes compressed single-file (`OSNP`) and sharded (`OSNM`/`OSNS`) portable snapshots.
- **`okf-search-parser`** parses OKF v0.2 documents (OKF-YAML frontmatter + `pulldown-cmark` GFM Markdown body) in pure Rust so native and WASM builds produce byte-identical facts.
- **`okf-search-store`** provides native filesystem walking and the persistent immutable generation store (content-addressed compressed packs, keyed base/delta tables, atomic `CURRENT` commit, shared reader leases).

---

## Detail pages

This specification set layers on top of the repo-wide globals in [`.specs/`](../../README.md): [architecture-principles.md](../../architecture-principles.md), [development-guidelines.md](../../development-guidelines.md), and [canonical-types.schema.json](../../canonical-types.schema.json).

| Page | Topic |
|---|---|
| [01-domain-model.md](01-domain-model.md) | Opaque IDs, OKF entities, relationships, state machines, query patterns |
| [02-okf-parsing-and-resolution.md](02-okf-parsing-and-resolution.md) | Pure-Rust OKF-YAML and GFM parser, trust/lifecycle rules, citations, link safety |
| [03-indexing-and-storage.md](03-indexing-and-storage.md) | Indexing pipeline, mutations, native disk store, memory store, portable snapshots |
| [04-retrieval-and-evidence.md](04-retrieval-and-evidence.md) | Query modes, filters, ranking, evidence assembly, freshness, 64 KiB payload budget |
| [05-rust-library-and-cli.md](05-rust-library-and-cli.md) | Embeddable Rust crate API and local CLI contract |
| [06-wasm-and-js-sdk.md](06-wasm-and-js-sdk.md) | `wasm-bindgen` bindings and universal Node.js + Web TypeScript wrapper |
| [07-development.md](07-development.md) | Per-package limits, security model, conformance fixtures, and verification gates |
| [08-benchmark-and-evaluation.md](08-benchmark-and-evaluation.md) | Criterion performance benchmarks and accuracy harness against `inkling-research-graph` |
| [canonical-types.schema.json](canonical-types.schema.json) | Authoritative Draft 2020-12 JSON Schema for all `okf-search` entities and envelopes |

---

## Scope summary

This repository is greenfield (`Status: Draft`); no Rust crates or TypeScript packages exist on the branch yet. Each row below states the designed capability covered by this specification set and its current branch status.

| Area | Designed capability | Branch status |
|---|---|---|
| Domain model and IDs | Opaque collision-free IDs, explicit bundles, structured metadata, citations | Specified (unimplemented) |
| Pure-Rust OKF parser | OKF-YAML subset + GFM Markdown parser verified against `tree-sitter-okf` fixtures | Specified (unimplemented) |
| Indexing and mutation | Explicit roots, filesystem `reindex`/`sync`, direct `upsert`/`remove`, proportional repair | Specified (unimplemented) |
| Storage and snapshots | Native generation store, in-memory oracle, compressed `OSNP` + sharded `OSNM`/`OSNS` | Specified (unimplemented) |
| Retrieval and evidence | `lookup`, `search` (5 intents), `relations`, `read`, 64 KiB hash-verified evidence packing | Specified (unimplemented) |
| Rust library and CLI | Embeddable `okf-search` crate + thin `okf-search` binary (text + JSON) | Specified (unimplemented) |
| WASM + Node.js / Web SDK | `wasm32-unknown-unknown` build + pure-ESM `okf-search-wasm` npm package | Specified (unimplemented) |
| Benchmarks and accuracy | Criterion performance suites + IR/attribution harness over `inkling-research-graph` | Specified (unimplemented) |

---

## Assumptions and open questions

**Assumptions**

- The OKF v0.2 specification (pinned at `GoogleCloudPlatform/open-knowledge-format` commit `ad30107`) defines the normative bundle, frontmatter, trust, lifecycle, and attribution semantics.
- The sibling `tree-sitter-okf` repository's `test/helpers/cases.json` and pinned OKF example bundles remain available as differential conformance fixtures.
- Consumers using the WASM package in browsers supply document bytes or prebuilt snapshot bytes from application storage (IndexedDB, OPFS, HTTP fetch, or memory) because browsers expose no POSIX filesystem.

**Decisions**

- *Standalone isolation from `graph-search`.* **Build `okf-search` as a completely isolated standalone MIT project with zero shared crates or reverse migration dependency on `graph-search`.** `graph-search` remains a separate research experiment; isolating `okf-search` prevents code-search concerns from coupling to the OKF product.
- *Published package identifiers.* **Use `okf-search` on crates.io and `okf-search-wasm` on npm.** Distinct, explicit registry names keep the Rust crate and universal Node.js/Web WASM package unambiguous.
- *Explicit bundle registration.* **Caller-assigned `bundle_key` + root (or virtual bundle), never heuristic `index.md` discovery.** Heuristic discovery misses index-free bundles and absorbs unrelated Markdown files; explicit registration makes membership deterministic across filesystem and in-memory/WASM hosts.
- *Unified mutation and compressed sharded snapshot contract.* **Support filesystem `reindex`/`sync`, direct document `upsert`/`remove`, compressed single-file `OSNP`, and parallel-load sharded `OSNM`/`OSNS` over the same core projector.** Every target (Rust app, CLI, Node.js, Web) creates, updates, persists, and searches large OKF indexes through one domain model.

**Open questions**

(None at this stage.)
