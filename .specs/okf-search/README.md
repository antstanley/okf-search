# okf-search — Package Specifications

**Read first:** The repo-wide architecture, coding discipline, and shared schema primitives live in the global specifications at [`.specs/`](../README.md):

- [Architecture Principles](../architecture-principles.md)
- [Development Guidelines](../development-guidelines.md)
- [Shared Canonical Types Schema](../canonical-types.schema.json)

## Specification pages

| Page | Topic |
|---|---|
| [00-overview.md](specs/00-overview.md) | Problem, goals, non-goals, system shape, and scope summary |
| [01-domain-model.md](specs/01-domain-model.md) | Opaque IDs, OKF entities, relationships, lifecycles, and required query patterns |
| [02-okf-parsing-and-resolution.md](specs/02-okf-parsing-and-resolution.md) | Pure-Rust OKF-YAML and GFM parser, trust/lifecycle/staleness rules, citations, and link safety |
| [03-indexing-and-storage.md](specs/03-indexing-and-storage.md) | Indexing pipeline, direct mutations, native generation store, memory store, and portable `OSNP` snapshots |
| [04-retrieval-and-evidence.md](specs/04-retrieval-and-evidence.md) | Query surface, structured filters, ranking, 64 KiB evidence assembly, and freshness policy |
| [05-rust-library-and-cli.md](specs/05-rust-library-and-cli.md) | Embeddable Rust crate API (`okf-search`) and local CLI (`okf-search-cli`) contract |
| [06-wasm-and-js-sdk.md](specs/06-wasm-and-js-sdk.md) | `wasm-bindgen` bindings (`okf-search-wasm`) and universal Node.js + Web TypeScript SDK |
| [07-development.md](specs/07-development.md) | Package limits, threat model, conformance fixtures, quality evaluation, and Criterion benchmarks |
| [canonical-types.schema.json](specs/canonical-types.schema.json) | Authoritative Draft 2020-12 JSON Schema for `okf-search` entities, requests, and envelopes |
