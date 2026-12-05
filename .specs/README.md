# okf-search Specifications

Canonical design specifications, engineering guidelines, and JSON Schema contracts for the `okf-search` repository.

## Global specifications (repo-wide)

Cross-cutting standards that apply to every crate and package in this workspace:

| Document | Topic |
|---|---|
| [architecture-principles.md](architecture-principles.md) | Hexagonal layering, workspace layout, inward dependency graph, cross-cutting conventions, stack baseline |
| [development-guidelines.md](development-guidelines.md) | Tiger Style discipline, Rust and TypeScript conventions, jujutsu (`jj`) workflow, AI-agent rules, definition of done |
| [canonical-types.schema.json](canonical-types.schema.json) | Repo-wide Draft 2020-12 JSON Schema primitives (`ContentHash`, `BundleKey`, `RelativePath`, `SourceSpan`, `Truncation`, `ErrorEnvelope`) |

## Per-package specifications

| Package | Index | Overview |
|---|---|---|
| `okf-search` (Rust library, CLI, and Node.js / Web WASM SDK) | [okf-search/README.md](okf-search/README.md) | [okf-search/specs/00-overview.md](okf-search/specs/00-overview.md) |
