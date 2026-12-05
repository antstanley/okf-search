/**
 * Valibot boundary schemas matching `.specs/okf-search/specs/canonical-types.schema.json`.
 *
 * Every wire object preserves canonical `snake_case` field names with strict unknown-key rejection
 * on inputs so malformed JS payloads fail deterministically before crossing into WASM.
 */

import * as v from 'valibot';

const RESPONSE_BYTES_MIN = 512;
const RESPONSE_BYTES_MAX = 65_536;
const QUERY_FIELD_BYTES_MAX = 8_192;
const DOCUMENT_BYTES_DEFAULT_MAX = 4_194_304;
const DOCUMENT_BYTES_HARD_MAX = 33_554_432;
export const SHARD_CONCURRENCY_DEFAULT = 6;
export const SHARD_CONCURRENCY_MAX = 16;
const SHARD_TARGET_RAW_BYTES_MIN = 65_536;
const SHARD_TARGET_RAW_BYTES_DEFAULT = 2_097_152;
const SHARD_TARGET_RAW_BYTES_MAX = 16_777_216;
export const SNAPSHOT_BYTES_MAX = 268_435_456;

const NonEmptyStringSchema = v.pipe(v.string(), v.minLength(1));

export const BundleKeySchema = v.pipe(
  v.string(),
  v.minLength(1),
  v.maxLength(128),
  v.regex(/^[A-Za-z0-9._-]+$/),
);

export const RelativePathSchema = v.pipe(
  v.string(),
  v.minLength(1),
  v.maxLength(4096),
  v.check(
    (s) =>
      !s.startsWith('/') &&
      !s.endsWith('/') &&
      !s.includes('\\') &&
      !s.includes('\0') &&
      !s.includes('//') &&
      s.split('/').every((seg) => seg.length > 0 && seg !== '.' && seg !== '..'),
  ),
);

/** Returns `true` if `fileName` is a single safe local `.osns` shard filename without traversal. */
export function isSafeShardFileName(fileName: string): boolean {
  return (
    fileName.length > 0 &&
    !fileName.includes('/') &&
    !fileName.includes('\\') &&
    !fileName.includes(':') &&
    fileName !== '.' &&
    fileName !== '..' &&
    fileName.endsWith('.osns')
  );
}

const EntityIdSchema = v.pipe(v.string(), v.regex(/^(doc|con|sec|src|fn|occ|edg)_[0-9a-f]{32}$/));

const ContentHashSchema = v.pipe(v.string(), v.regex(/^blake3:[0-9a-f]{64}$/));
const GenerationIdSchema = v.pipe(v.string(), v.regex(/^g-[0-9a-f-]+$/));
const TimestampSchema = v.pipe(v.string(), v.minLength(10));

const ErrorCodeSchema = v.picklist([
  'invalid_request',
  'invalid_config',
  'ambiguous_entity',
  'not_found',
  'not_indexed',
  'incompatible_index',
  'source_unavailable',
  'source_mismatch',
  'corrupt_store',
  'corrupt_snapshot',
  'cancelled',
  'deadline_exceeded',
  'result_budget_exceeded',
  'incomplete_maintenance',
  'indeterminate_commit',
  'read_only',
  'io_error',
]);
export type ErrorCode = v.InferOutput<typeof ErrorCodeSchema>;

export const ErrorEnvelopeSchema = v.object({
  code: ErrorCodeSchema,
  message: NonEmptyStringSchema,
  details: v.optional(v.nullable(v.record(v.string(), v.unknown()))),
});
export type ErrorEnvelope = v.InferOutput<typeof ErrorEnvelopeSchema>;

const SourceSpanSchema = v.object({
  byte_start: v.pipe(v.number(), v.integer(), v.minValue(0)),
  byte_end: v.pipe(v.number(), v.integer(), v.minValue(0)),
  start_line: v.pipe(v.number(), v.integer(), v.minValue(1)),
  end_line: v.pipe(v.number(), v.integer(), v.minValue(1)),
});
export type SourceSpan = v.InferOutput<typeof SourceSpanSchema>;

const LineSpanSchema = v.pipe(
  v.strictObject({
    start_line: v.pipe(v.number(), v.integer(), v.minValue(1)),
    end_line: v.pipe(v.number(), v.integer(), v.minValue(1)),
  }),
  v.check((s) => s.start_line <= s.end_line, 'start_line must be <= end_line'),
);
export type LineSpan = v.InferOutput<typeof LineSpanSchema>;

const TruncationKindSchema = v.picklist([
  'bytes',
  'results',
  'candidates',
  'postings',
  'dictionary_entries',
  'nodes',
  'edges',
  'returned_edges',
  'occurrences',
  'source_files',
  'source_bytes',
  'context_windows',
  'walk_entries',
  'positional_bytes',
  'positional_tokens',
  'positional_witnesses',
  'metadata_values',
  'diagnostics',
  'source_regions',
  'unloaded_shards',
]);

const TruncationSchema = v.object({
  kind: TruncationKindSchema,
  limit: v.pipe(v.number(), v.integer(), v.minValue(0)),
  omitted: v.optional(v.nullable(v.pipe(v.number(), v.integer(), v.minValue(1)))),
  message: NonEmptyStringSchema,
});
export type Truncation = v.InferOutput<typeof TruncationSchema>;

const CountPrecisionSchema = v.variant('kind', [
  v.object({ kind: v.literal('exact'), value: v.pipe(v.number(), v.integer(), v.minValue(0)) }),
  v.object({ kind: v.literal('at_least'), value: v.pipe(v.number(), v.integer(), v.minValue(0)) }),
  v.object({ kind: v.literal('unknown') }),
]);
export type CountPrecision = v.InferOutput<typeof CountPrecisionSchema>;

export const AdmissionPolicySchema = v.strictObject({
  include_hidden: v.optional(v.boolean(), false),
  respect_ignore: v.optional(v.boolean(), true),
  allow_markdown_extension: v.optional(v.boolean(), false),
  max_document_bytes: v.optional(
    v.pipe(v.number(), v.integer(), v.minValue(1), v.maxValue(DOCUMENT_BYTES_HARD_MAX)),
    DOCUMENT_BYTES_DEFAULT_MAX,
  ),
  excludes: v.optional(v.array(NonEmptyStringSchema), []),
});
export type AdmissionPolicy = v.InferOutput<typeof AdmissionPolicySchema>;
export type AdmissionPolicyInput = v.InferInput<typeof AdmissionPolicySchema>;

export const BundleRegistrationSchema = v.strictObject({
  bundle_key: BundleKeySchema,
  root_display: v.optional(v.nullable(v.string())),
  okf_version: v.optional(v.nullable(v.string())),
  policy: v.optional(AdmissionPolicySchema, () => ({
    include_hidden: false,
    respect_ignore: true,
    allow_markdown_extension: false,
    max_document_bytes: DOCUMENT_BYTES_DEFAULT_MAX,
    excludes: [],
  })),
});
export type BundleRegistration = v.InferInput<typeof BundleRegistrationSchema>;

export const DocumentInputSchema = v.strictObject({
  relative_path: RelativePathSchema,
  content: v.string(),
});
export type DocumentInput = v.InferOutput<typeof DocumentInputSchema>;

export const MutationOpSchema = v.variant('op', [
  v.strictObject({ op: v.literal('register_bundle'), bundle: BundleRegistrationSchema }),
  v.strictObject({ op: v.literal('unregister_bundle'), bundle_key: BundleKeySchema }),
  v.strictObject({
    op: v.literal('upsert_document'),
    bundle_key: BundleKeySchema,
    relative_path: RelativePathSchema,
    content: v.string(),
  }),
  v.strictObject({
    op: v.literal('remove_document'),
    bundle_key: BundleKeySchema,
    relative_path: RelativePathSchema,
  }),
  v.strictObject({
    op: v.literal('upsert_artifact'),
    bundle_key: BundleKeySchema,
    relative_path: RelativePathSchema,
  }),
  v.strictObject({
    op: v.literal('remove_artifact'),
    bundle_key: BundleKeySchema,
    relative_path: RelativePathSchema,
  }),
  v.strictObject({
    op: v.literal('replace_bundle'),
    bundle_key: BundleKeySchema,
    documents: v.array(DocumentInputSchema),
  }),
]);
export type MutationOp = v.InferInput<typeof MutationOpSchema>;

const SnapshotCompressionSchema = v.picklist(['none', 'deflate', 'lz4']);
export type SnapshotCompression = v.InferOutput<typeof SnapshotCompressionSchema>;

export const SnapshotOptionsSchema = v.strictObject({
  include_source_text: v.optional(v.boolean(), true),
  compression: v.optional(SnapshotCompressionSchema, 'deflate'),
});
export type SnapshotOptions = v.InferInput<typeof SnapshotOptionsSchema>;

export const ShardedSnapshotOptionsSchema = v.strictObject({
  include_source_text: v.optional(v.boolean(), true),
  include_deps: v.optional(v.boolean(), true),
  compression: v.optional(SnapshotCompressionSchema, 'deflate'),
  target_shard_raw_bytes: v.optional(
    v.pipe(
      v.number(),
      v.integer(),
      v.minValue(SHARD_TARGET_RAW_BYTES_MIN),
      v.maxValue(SHARD_TARGET_RAW_BYTES_MAX),
    ),
    SHARD_TARGET_RAW_BYTES_DEFAULT,
  ),
});
export type ShardedSnapshotOptions = v.InferInput<typeof ShardedSnapshotOptionsSchema>;

export const CreateIndexOptionsSchema = v.strictObject({
  compat_root_fallback: v.optional(v.boolean()),
  lenient_dates: v.optional(v.boolean()),
  as_of: v.optional(TimestampSchema),
});
export type CreateIndexOptions = v.InferInput<typeof CreateIndexOptionsSchema>;
export type OpenSnapshotOptions = CreateIndexOptions;

const ShardRoleSchema = v.picklist(['meta', 'regions', 'deps', 'source']);
export type ShardRole = v.InferOutput<typeof ShardRoleSchema>;

export const ShardDescriptorSchema = v.object({
  id: NonEmptyStringSchema,
  role: ShardRoleSchema,
  bucket: v.pipe(v.number(), v.integer(), v.minValue(0)),
  file: RelativePathSchema,
  blake3: ContentHashSchema,
  compressed_bytes: v.pipe(v.number(), v.integer(), v.minValue(0)),
  raw_bytes: v.pipe(v.number(), v.integer(), v.minValue(0)),
  document_count: v.pipe(v.number(), v.integer(), v.minValue(0)),
});
export type ShardDescriptor = v.InferOutput<typeof ShardDescriptorSchema>;

const VersionVectorSchema = v.object({
  okf_profile: NonEmptyStringSchema,
  parser_extraction: v.pipe(v.number(), v.integer(), v.minValue(1)),
  metadata_policy: v.pipe(v.number(), v.integer(), v.minValue(1)),
  analyzer_chunker: v.pipe(v.number(), v.integer(), v.minValue(1)),
  unicode: v.tuple([v.number(), v.number(), v.number()]),
  store_format: v.pipe(v.number(), v.integer(), v.minValue(1)),
  snapshot_format: v.pipe(v.number(), v.integer(), v.minValue(1)),
  ranker_policy: v.pipe(v.number(), v.integer(), v.minValue(1)),
  wire_schema: v.pipe(v.number(), v.integer(), v.minValue(1)),
});
export type VersionVector = v.InferOutput<typeof VersionVectorSchema>;

const StoreCountsSchema = v.object({
  bundles: v.pipe(v.number(), v.integer(), v.minValue(0)),
  documents: v.pipe(v.number(), v.integer(), v.minValue(0)),
  concepts: v.pipe(v.number(), v.integer(), v.minValue(0)),
  sections: v.pipe(v.number(), v.integer(), v.minValue(0)),
  sources: v.pipe(v.number(), v.integer(), v.minValue(0)),
  footnotes: v.pipe(v.number(), v.integer(), v.minValue(0)),
  occurrences: v.pipe(v.number(), v.integer(), v.minValue(0)),
  edges: v.pipe(v.number(), v.integer(), v.minValue(0)),
  artifacts: v.pipe(v.number(), v.integer(), v.minValue(0)),
  diagnostics: v.pipe(v.number(), v.integer(), v.minValue(0)),
});
export type StoreCounts = v.InferOutput<typeof StoreCountsSchema>;

const CoverageSchema = v.object({
  complete: v.boolean(),
  skipped_oversized_files: v.pipe(v.number(), v.integer(), v.minValue(0)),
  skipped_binary_files: v.pipe(v.number(), v.integer(), v.minValue(0)),
  skipped_invalid_utf8_files: v.pipe(v.number(), v.integer(), v.minValue(0)),
  skipped_symlink_entries: v.pipe(v.number(), v.integer(), v.minValue(0)),
  quarantined_files: v.pipe(v.number(), v.integer(), v.minValue(0)),
  unreadable_entries: v.pipe(v.number(), v.integer(), v.minValue(0)),
});
export type Coverage = v.InferOutput<typeof CoverageSchema>;

export const ShardManifestSchema = v.object({
  format_version: v.pipe(v.number(), v.integer(), v.minValue(1)),
  compression: SnapshotCompressionSchema,
  shard_count: v.pipe(v.number(), v.integer(), v.minValue(1), v.maxValue(256)),
  versions: VersionVectorSchema,
  bundles: v.array(v.unknown()),
  counts: StoreCountsSchema,
  coverage: CoverageSchema,
  shards: v.array(ShardDescriptorSchema),
});
export type ShardManifest = v.InferOutput<typeof ShardManifestSchema>;

export const ShardLoadStateSchema = v.object({
  total_shards: v.pipe(v.number(), v.integer(), v.minValue(0)),
  loaded_shards: v.pipe(v.number(), v.integer(), v.minValue(0)),
  loaded_roles: v.array(ShardRoleSchema),
  unloaded_roles: v.array(ShardRoleSchema),
  missing_shard_ids: v.array(NonEmptyStringSchema),
});
export type ShardLoadState = v.InferOutput<typeof ShardLoadStateSchema>;

export const SyncReportSchema = v.object({
  generation_id: GenerationIdSchema,
  parsed_documents: v.pipe(v.number(), v.integer(), v.minValue(0)),
  rebound_documents: v.pipe(v.number(), v.integer(), v.minValue(0)),
  retained_documents: v.pipe(v.number(), v.integer(), v.minValue(0)),
  removed_documents: v.pipe(v.number(), v.integer(), v.minValue(0)),
  quarantined_documents: v.pipe(v.number(), v.integer(), v.minValue(0)),
  counts: StoreCountsSchema,
  coverage: CoverageSchema,
  elapsed_ms: v.pipe(v.number(), v.integer(), v.minValue(0)),
  truncations: v.optional(v.array(TruncationSchema), []),
});
export type SyncReport = v.InferOutput<typeof SyncReportSchema>;
export type MutationReport = SyncReport;

const EntityKindSchema = v.picklist([
  'concept',
  'section',
  'index',
  'log',
  'non_conformant',
  'artifact',
]);
const DeclaredTrustTierSchema = v.picklist([
  'unverified',
  'human_reviewed',
  'machine_confirmed',
  'invalid',
]);
const ContentStalenessSchema = v.picklist(['none', 'fresh', 'stale', 'unknown']);
const FreshnessModeSchema = v.picklist(['metadata', 'content', 'unchecked']);
const DiagnosticSeveritySchema = v.picklist(['error', 'warning', 'info']);
const LookupBySchema = v.picklist([
  'entity_id',
  'concept_key',
  'path',
  'title',
  'resource',
  'title_prefix',
]);
const SearchIntentSchema = v.picklist(['auto', 'terms', 'phrase', 'near', 'literal']);
const SearchGranularitySchema = v.picklist(['concept', 'section']);
const DetailLevelSchema = v.picklist(['compact', 'evidence']);
const AnalysisModeSchema = v.picklist(['split', 'identifiers']);
const RankingStrategySchema = v.picklist(['auto', 'fusion', 'metadata', 'body']);
const FieldNormalizationSchema = v.picklist(['combined', 'bm25f']);
const RelationContextSchema = v.picklist(['none', 'links', 'citations', 'both']);
const TraversalDirectionSchema = v.picklist(['out', 'in', 'both']);
const RelationKindSchema = v.picklist(['links_to', 'cites', 'field_ref', 'contains']);
const FieldRoleSchema = v.picklist(['computation', 'executor', 'attester', 'source_resource']);
const TargetStateSchema = v.picklist([
  'resolved',
  'directory',
  'missing',
  'excluded',
  'outside_bundle',
  'ambiguous',
  'external',
  'unsupported',
]);

const QueryFiltersSchema = v.strictObject({
  bundle_keys: v.optional(v.array(BundleKeySchema)),
  path_glob: v.optional(NonEmptyStringSchema),
  entity_kinds: v.optional(v.array(EntityKindSchema)),
  concept_types: v.optional(v.array(NonEmptyStringSchema)),
  resource: v.optional(NonEmptyStringSchema),
  tags_any: v.optional(v.array(NonEmptyStringSchema)),
  tags_all: v.optional(v.array(NonEmptyStringSchema)),
  lifecycle_statuses: v.optional(v.array(NonEmptyStringSchema)),
  trust_tiers: v.optional(v.array(DeclaredTrustTierSchema)),
  verification_valid: v.optional(v.boolean()),
  staleness: v.optional(v.array(ContentStalenessSchema)),
});
export type QueryFilters = v.InferInput<typeof QueryFiltersSchema>;

export const LookupRequestSchema = v.strictObject({
  by: LookupBySchema,
  value: v.pipe(v.string(), v.minLength(1), v.maxLength(QUERY_FIELD_BYTES_MAX)),
  filters: v.optional(QueryFiltersSchema),
  limit: v.optional(v.pipe(v.number(), v.integer(), v.minValue(1), v.maxValue(500))),
  as_of: v.optional(TimestampSchema),
});
export type LookupRequest = v.InferInput<typeof LookupRequestSchema>;

const TermMatchSchema = v.union([
  v.picklist(['any', 'all']),
  v.strictObject({
    at_least: v.pipe(v.number(), v.integer(), v.minValue(1), v.maxValue(128)),
  }),
]);

const SearchOptionsSchema = v.strictObject({
  analysis: v.optional(AnalysisModeSchema),
  ranking: v.optional(RankingStrategySchema),
  normalization: v.optional(FieldNormalizationSchema),
  term_match: v.optional(TermMatchSchema),
  phrase_gap: v.optional(v.pipe(v.number(), v.integer(), v.minValue(0), v.maxValue(4096))),
  near_window: v.optional(v.pipe(v.number(), v.integer(), v.minValue(1), v.maxValue(4096))),
  ignore_case: v.optional(v.boolean()),
  navigation_credit: v.optional(v.boolean()),
  relation_context: v.optional(RelationContextSchema),
  context_lines: v.optional(v.pipe(v.number(), v.integer(), v.minValue(0), v.maxValue(10))),
  explain: v.optional(v.boolean()),
});

const QueryLimitsSchema = v.strictObject({
  limit: v.optional(v.pipe(v.number(), v.integer(), v.minValue(1), v.maxValue(500))),
  max_bytes: v.optional(
    v.pipe(v.number(), v.integer(), v.minValue(RESPONSE_BYTES_MIN), v.maxValue(RESPONSE_BYTES_MAX)),
  ),
  max_nodes: v.optional(v.pipe(v.number(), v.integer(), v.minValue(1), v.maxValue(100_000))),
  max_edges: v.optional(v.pipe(v.number(), v.integer(), v.minValue(1), v.maxValue(500_000))),
  max_returned_edges: v.optional(
    v.pipe(v.number(), v.integer(), v.minValue(0), v.maxValue(10_000)),
  ),
  max_postings: v.optional(v.pipe(v.number(), v.integer(), v.minValue(1), v.maxValue(1_000_000))),
  max_source_files: v.optional(v.pipe(v.number(), v.integer(), v.minValue(0), v.maxValue(200_000))),
  max_source_bytes: v.optional(
    v.pipe(v.number(), v.integer(), v.minValue(0), v.maxValue(1_073_741_824)),
  ),
});

export const SearchRequestSchema = v.strictObject({
  query: v.pipe(v.string(), v.minLength(1), v.maxLength(QUERY_FIELD_BYTES_MAX)),
  intent: v.optional(SearchIntentSchema),
  granularity: v.optional(SearchGranularitySchema),
  detail: v.optional(DetailLevelSchema),
  filters: v.optional(QueryFiltersSchema),
  options: v.optional(SearchOptionsSchema),
  limits: v.optional(QueryLimitsSchema),
  as_of: v.optional(TimestampSchema),
});
export type SearchRequest = v.InferInput<typeof SearchRequestSchema>;

export const RelationsRequestSchema = v.strictObject({
  seed_id: EntityIdSchema,
  direction: v.optional(TraversalDirectionSchema),
  kinds: v.optional(v.array(RelationKindSchema)),
  field_roles: v.optional(v.array(FieldRoleSchema)),
  target_states: v.optional(v.array(TargetStateSchema)),
  depth: v.optional(v.pipe(v.number(), v.integer(), v.minValue(1), v.maxValue(4))),
  filters: v.optional(QueryFiltersSchema),
  limits: v.optional(QueryLimitsSchema),
  as_of: v.optional(TimestampSchema),
});
export type RelationsRequest = v.InferInput<typeof RelationsRequestSchema>;

const ReadTargetSchema = v.union([
  v.strictObject({ entity_id: EntityIdSchema }),
  v.strictObject({
    bundle_key: BundleKeySchema,
    relative_path: RelativePathSchema,
    lines: v.optional(LineSpanSchema),
  }),
]);
export type ReadTarget = v.InferInput<typeof ReadTargetSchema>;

export const ReadRequestSchema = v.strictObject({
  target: ReadTargetSchema,
  context_lines: v.optional(v.pipe(v.number(), v.integer(), v.minValue(0), v.maxValue(50))),
  max_bytes: v.optional(
    v.pipe(v.number(), v.integer(), v.minValue(RESPONSE_BYTES_MIN), v.maxValue(RESPONSE_BYTES_MAX)),
  ),
  as_of: v.optional(TimestampSchema),
});
export type ReadRequest = v.InferInput<typeof ReadRequestSchema>;

export const StatusRequestSchema = v.strictObject({
  freshness: v.optional(FreshnessModeSchema),
  as_of: v.optional(TimestampSchema),
});
export type StatusRequest = v.InferInput<typeof StatusRequestSchema>;

export const DiagnosticsRequestSchema = v.strictObject({
  bundle_keys: v.optional(v.array(BundleKeySchema)),
  severities: v.optional(v.array(DiagnosticSeveritySchema)),
  codes: v.optional(v.array(NonEmptyStringSchema)),
  limit: v.optional(v.pipe(v.number(), v.integer(), v.minValue(1), v.maxValue(1000))),
});
export type DiagnosticsRequest = v.InferInput<typeof DiagnosticsRequestSchema>;

const ExcerptSchema = v.object({
  role: v.picklist(['primary', 'complementary', 'navigation_entry', 'read_slice']),
  bundle_key: BundleKeySchema,
  relative_path: RelativePathSchema,
  source_hash: ContentHashSchema,
  span: SourceSpanSchema,
  text: v.string(),
  heading_ancestry: v.array(v.string()),
  table_header: v.optional(v.nullable(v.string())),
  fence_info: v.optional(v.nullable(v.string())),
  source_refs: v.array(v.string()),
  attribution_complete: v.boolean(),
});
export type Excerpt = v.InferOutput<typeof ExcerptSchema>;

const SearchItemSchema = v.object({
  entity_id: EntityIdSchema,
  entity_kind: EntityKindSchema,
  bundle_key: BundleKeySchema,
  relative_path: RelativePathSchema,
  concept_key: v.optional(v.nullable(v.string())),
  title: v.string(),
  concept_type: v.optional(v.nullable(v.string())),
  description: v.optional(v.nullable(v.string())),
  tags: v.optional(v.array(v.string()), []),
  trust: v.optional(v.nullable(v.record(v.string(), v.unknown()))),
  lifecycle: v.optional(v.nullable(v.record(v.string(), v.unknown()))),
  metadata_inherited: v.boolean(),
  connected: v.boolean(),
  score: v.optional(v.nullable(v.number())),
  metadata_rank: v.optional(v.nullable(v.number())),
  body_rank: v.optional(v.nullable(v.number())),
  excerpts: v.array(ExcerptSchema),
  omitted_regions: v.pipe(v.number(), v.integer(), v.minValue(0)),
});
export type SearchItem = v.InferOutput<typeof SearchItemSchema>;

const ResultContextSchema = v.object({
  schema_version: v.pipe(v.number(), v.integer(), v.minValue(1)),
  generation_id: v.optional(v.nullable(GenerationIdSchema)),
  as_of: TimestampSchema,
  freshness: FreshnessModeSchema,
  versions: VersionVectorSchema,
  bundles: v.array(v.record(v.string(), v.unknown())),
  coverage: CoverageSchema,
  staleness: v.object({
    changed_count: v.pipe(v.number(), v.integer(), v.minValue(0)),
    changed_paths: v.array(v.string()),
    omitted_changed_paths: v.optional(v.nullable(v.number())),
  }),
  source_identities: v.record(v.string(), v.record(v.string(), v.unknown())),
  sources_table: v.record(v.string(), v.record(v.string(), v.unknown())),
  shard_state: v.optional(v.nullable(ShardLoadStateSchema)),
});
export type ResultContext = v.InferOutput<typeof ResultContextSchema>;

export const LookupResultSchema = v.object({
  context: ResultContextSchema,
  ambiguous: v.boolean(),
  items: v.array(SearchItemSchema),
  total_matches: CountPrecisionSchema,
  truncations: v.array(TruncationSchema),
});
export type LookupResult = v.InferOutput<typeof LookupResultSchema>;

export const SearchResultSchema = v.object({
  context: ResultContextSchema,
  plan: v.optional(v.nullable(v.record(v.string(), v.unknown()))),
  items: v.array(SearchItemSchema),
  edges: v.array(v.record(v.string(), v.unknown())),
  total_matches: CountPrecisionSchema,
  truncations: v.array(TruncationSchema),
});
export type SearchResult = v.InferOutput<typeof SearchResultSchema>;

export const RelationsResultSchema = v.object({
  context: ResultContextSchema,
  seed_id: EntityIdSchema,
  nodes: v.array(SearchItemSchema),
  edges: v.array(v.record(v.string(), v.unknown())),
  occurrences: v.array(v.record(v.string(), v.unknown())),
  truncations: v.array(TruncationSchema),
});
export type RelationsResult = v.InferOutput<typeof RelationsResultSchema>;

export const ReadResultSchema = v.object({
  context: ResultContextSchema,
  entity_id: v.optional(v.nullable(EntityIdSchema)),
  excerpts: v.array(ExcerptSchema),
  truncations: v.array(TruncationSchema),
});
export type ReadResult = v.InferOutput<typeof ReadResultSchema>;

export const StatusResultSchema = v.object({
  indexed: v.boolean(),
  generation: v.optional(v.nullable(v.record(v.string(), v.unknown()))),
  context: ResultContextSchema,
});
export type StatusResult = v.InferOutput<typeof StatusResultSchema>;

export const DiagnosticsResultSchema = v.object({
  context: ResultContextSchema,
  diagnostics: v.array(v.record(v.string(), v.unknown())),
  total_diagnostics: CountPrecisionSchema,
  truncations: v.array(TruncationSchema),
});
export type DiagnosticsResult = v.InferOutput<typeof DiagnosticsResultSchema>;
