# RAGite requirements derived from Hausteich

Status: consolidated. These requirements are recorded in RAGite's `SPEC.md` as `REQ-106` through `REQ-124`; the shape decisions are recorded as `REQ-125` through `REQ-144`. RAGite issues #108, #117, #156, #157 and #158 are closed, and so are #154, #155, #168, #182 and #201.

Source documents: [SPEC.md](SPEC.md) and [STACK.md](STACK.md) in this repository.

## Scope

These requirements cover the first cut of Hausteich and the room the first implementation must leave for later Rinnsale. RAGite's crate layout, public API names and release process are settled in RAGite's `SPEC.md` and `DESIGN.md`.

Requirement IDs are stable. A removed requirement keeps its number and is not reused.

## Requirements

### Embedding in Hausteich

**RAGITE-1: Rust library in the Hausteich process**
RAGite can be used as a Rust library inside a process that owns one SQLite database. It does not require a loadable SQLite extension, a separate server or a non-Rust host.
Done when: a Rust test program opens a SQLite database, creates a RAGite table, inserts, updates, deletes and searches, with no extension loading.

**RAGITE-2: One SQLite file and caller-owned tables**
Documents, chunks, vectors and full-text index live in the same SQLite file as Hausteich's own tables. Hausteich can keep item fields (source, kind, author, date, container and the Rinnsal's custom fields) in its own tables and join them to RAGite document and chunk ids.
Done when: a test stores item fields in a caller table, joins them to RAGite hits, and gets both the fields and the chunk position.

**RAGITE-3: Stable document and chunk linkage**
Every stored item has a stable document id. Every chunk has an id, its document id, source, start and end, heading path, metadata and text. A hit links back to its document and position. Deleted ids are not reused.
Done when: tests cover insert, update, delete, returned offsets and ids.

### Chunking and context

**RAGITE-4: Caller-supplied chunkers**
A Rust host can supply its own chunker for one or more formats, selected per format, while keeping RAGite's built-in cutters for other formats. Hausteich does not have to patch RAGite to cut an item its own way.
Done when: a test registers a custom chunker and the built-in cutters, inserts documents of each format, and finds the custom chunks stored and searchable.

**RAGITE-5: Built-in cutters are reusable**
RAGite's built-in cutters for `text/plain`, `text/markdown`, `text/html` and `application/vnd.docling.document+json` are available to a Rust host as public components, so Hausteich can reuse or wrap them.
Done when: a test calls a built-in cutter through the public interface and stores or wraps its result.

**RAGITE-6: Caller chunks keep their boundaries**
When Hausteich supplies chunks, RAGite stores and returns the boundaries, offsets, heading paths and metadata Hausteich supplied. RAGite's built-in chunk length, overlap and heading rules do not constrain caller-supplied chunks.
Done when: a test supplies chunks longer than 512 Unicode scalars and with a different overlap, and they are stored, returned and searched unchanged.

**RAGITE-7: Item context travels with each chunk**
The item's title (mail subject, file name, document title) is carried as the outermost heading-path entry of every chunk. RAGite embeds and full-text indexes it together with the chunk. The stored and returned chunk text stays the chunk's own text. An item without a title adds no entry; for a Docling document, the item title sits above the document's own heading path.
Done when: a search for a word that appears only in the title finds a body chunk, while the returned chunk text and offsets are unchanged.

**RAGITE-8: Heading paths and metadata survive**
RAGite stores and returns each chunk's heading path and metadata, including for Markdown, HTML and Docling documents.
Done when: tests cover heading paths and metadata for each built-in format.

### Model and languages

**RAGITE-9: Multilingual model for the first cut**
The first-cut embedding model is the built-in `potion-multilingual-128M` (MIT, 101 languages), enabled at build time through the `ragite-models` feature and covering English, German, Spanish and Portuguese. Embeddings are computed locally on the CPU. Its technical id, dimension and cutoff are stored in the table's model descriptor; it is not downloaded at run time.
Done when: a build with `potion-multilingual-128M` embeds and searches text in all four languages, and the table reports the model's technical id.

**RAGITE-10: Cutoff follows the model**
The maximum cosine distance used by vector search belongs to the model in use. A build or table using a different model must not silently apply the cutoff measured for `potion-retrieval-32M`. For `potion-multilingual-128M` the table's model descriptor stores the cutoff; the built-in default is `1.0`. Hausteich's calibrated cutoff is `0.75`, stored in the table descriptor: in synthetic acceptance calibration, same-language paraphrases and cross-language semantic queries are within ~0.50 cosine distance, while an unrelated query for a replaced-only token (`xylophonequartz` against `New title\nnewword only in the second version`) is 0.9485; 0.75 rejects the unrelated vector while keeping semantic hits.
Done when: the cutoff for `potion-multilingual-128M` is recorded and a test shows it is applied; changing the model does not require editing the search logic.

**RAGITE-11: Full-text search for the target languages**
Full-text indexing and search work for English, German, Spanish and Portuguese, including case and diacritics, without requiring stemming.
Done when: tests with accented words, case differences and multi-token queries in all four languages match as specified.

### Search and results

**RAGITE-12: Hybrid search without a language model**
Search combines vector and full-text ranking without an LLM or other external service. It returns ranked hits with a score, chunk text, document id, offsets, heading path and metadata, and supports a caller-supplied limit.
Done when: tests show hybrid results, scores, ordering and limits with no network or model service.

**RAGITE-13: Caller-defined fields in results and filters**
A search can be restricted using fields Hausteich stores in its own tables. All six filters (`sources`, `kinds`, `author`, `container`, `after`, `before`) narrow candidates before ranking. `sources`, `kinds`, `author` and `container` use equality or `IN`; `after` is inclusive and `before` exclusive, both ISO-8601 UTC dates.
Done when: tests cover each field and show that candidates are narrowed before ranking.

**RAGITE-14: Chunk-level and grouped document-level hits**
A search returns both chunk-level hits with document id, chunk id, offsets and score, and grouped document-level hits by document id with up to three best passages ordered by score. The item score is its best chunk score. Hausteich uses the grouped document-level surface.
Done when: a test returns several chunks of one document as chunk-level hits and as one grouped document-level hit.

### Updates, transactions and concurrency

**RAGITE-15: Replacing and removing an item is atomic**
Replacing a document replaces its chunks, vectors and full-text rows in one transaction. Deleting a document removes all of them. A failed statement or rolled-back transaction leaves the previous state and no stale chunks.
Done when: tests cover insert, update, delete and rollback, with searches before and after.

**RAGITE-16: Writer connections and concurrent searches**
RAGite supports more than one writer connection and concurrent searches in one process on one SQLite database. SQLite serializes write transactions; searches see only committed state and do not fail because a write is in progress. SQLite write contention is reported so Hausteich can retry; the documented setup uses WAL mode.
Done when: a concurrency test runs several writer connections and readers under WAL and observes committed results only, no partial item and no corruption.

### Formats and later cuts

**RAGITE-17: Text-only formats from Hausteich**
RAGite accepts `text/plain`, `text/markdown`, `text/html` and Docling JSON from Hausteich and stores text only. It does not require binary originals or picture data.
Done when: tests insert each format, including a Docling document without picture data, and no binary content is stored.

**RAGITE-18: Docling documents from docling-serve**
Docling documents produced by `docling-serve` v1.43.0 produce the expected chunks, heading paths, pages and element references. RAGite accepts any `DoclingDocument`, records its schema version, and warns on an unknown version.
Done when: fixtures from v1.43.0 (a text PDF, a scanned PDF, a DOCX with headings and a table) pass tests.

**RAGITE-19: Later Rinnsale need no core change**
Items from the later Rinnsale (folders, paperless-ngx) use the supported formats and caller-owned fields, so adding them does not require a change to RAGite's core.
Done when: tests insert the formats and fields those Rinnsale will use.

## Non-requirements

- No performance target, throughput guarantee, latency guarantee, size target or commitment to measure anything. The owner tests on his own machine outside these specs.
- No answer generation, LLM calls or reranking.
- No storage of originals or pictures.
- No HTTP server or user interface.
- Hausteich may replace RAGite if it does not fit or is not fast enough. RAGite must not be hard-coded into Hausteich's public interfaces.

## Traceability

| Hausteich source | RAGite requirements |
| --- | --- |
| SPEC.md 1, 5, 6; STACK.md Search core | RAGITE-1, 2, 12, 13, 14 |
| SPEC.md 3, 5 | RAGITE-2, 3, 15 |
| SPEC.md 5; STACK.md Chunking | RAGITE-4, 5, 6, 7, 8 |
| SPEC.md 5; STACK.md multilingual model | RAGITE-9, 10, 11 |
| SPEC.md 3.6, 8 | RAGITE-15, 16 |
| SPEC.md 3.2, 4, 5; STACK.md Docling conversion | RAGITE-17, 18, 19 |
| STACK.md consequences | RAGITE-1, 9, 10, non-requirements |

### Test coverage

The following table maps each requirement to Hausteich tests and to the corresponding contract test in RAGite's [test specification](https://github.com/pihme/ragite/blob/main/TESTSPEC.md). The RAGite contract test IDs are separate from the Hausteich test case IDs in [TESTSPEC.md](TESTSPEC.md), which appear in many Hausteich test names.

| Requirement | RAGite requirement | Hausteich tests | RAGite contract test |
| --- | --- | --- | --- |
| RAGITE-1: Rust library in the Hausteich process | REQ-106 | [`crates/hausteich-server/src/search/ragite.rs`](crates/hausteich-server/src/search/ragite.rs):<br>[`tc_63_search_core_uses_host_transaction_and_never_commits`](crates/hausteich-server/src/search/ragite.rs#L894)<br>[`tc_12_tc_17_tc_63_tc_92_search_core_replaces_chunks_with_stable_doc_id`](crates/hausteich-server/src/search/ragite.rs#L982)<br><br>[`crates/hausteich-server/tests/intake_search.rs`](crates/hausteich-server/tests/intake_search.rs):<br>[`tc_14_tc_23_tc_90_delete_item_descendants_and_unknown_id`](crates/hausteich-server/tests/intake_search.rs#L1852) | [TC-291](https://github.com/pihme/ragite/blob/main/TESTSPEC.md#req-106) |
| RAGITE-2: One SQLite file and caller-owned tables | REQ-107 | [`crates/hausteich-server/tests/intake_search.rs`](crates/hausteich-server/tests/intake_search.rs):<br>[`tc_61_model_descriptor_and_sqlite_persistence`](crates/hausteich-server/tests/intake_search.rs#L770)<br>[`tc_65_grouped_hits_passages_scores_and_metadata`](crates/hausteich-server/tests/intake_search.rs#L344)<br>[`tc_02_tc_11_tc_15_tc_68_deliver_and_get_item_with_all_fields`](crates/hausteich-server/tests/intake_search.rs#L2548)<br><br>[`crates/hausteich-server/src/search/ragite.rs`](crates/hausteich-server/src/search/ragite.rs):<br>[`tc_61_builtin_model_descriptor_and_ragite_meta`](crates/hausteich-server/src/search/ragite.rs#L804) | [TC-292](https://github.com/pihme/ragite/blob/main/TESTSPEC.md#req-107) |
| RAGITE-3: Stable document and chunk linkage | REQ-108 | [`crates/hausteich-server/src/search/ragite.rs`](crates/hausteich-server/src/search/ragite.rs):<br>[`tc_60_title_context_heading_path_and_offsets`](crates/hausteich-server/src/search/ragite.rs#L681)<br>[`tc_12_tc_17_tc_63_tc_92_search_core_replaces_chunks_with_stable_doc_id`](crates/hausteich-server/src/search/ragite.rs#L982)<br>[`replace_preserves_doc_id_and_replaces_chunks`](crates/hausteich-server/src/search/ragite.rs#L1196)<br>[`tc_17_tc_92_replacement_drops_old_only_token_from_search`](crates/hausteich-server/src/search/ragite.rs#L1083)<br><br>[`crates/hausteich-server/tests/intake_search.rs`](crates/hausteich-server/tests/intake_search.rs):<br>[`tc_12_tc_14_tc_17_tc_90_tc_92_replacement_replaces_all_fields_and_chunks`](crates/hausteich-server/tests/intake_search.rs#L1648)<br>[`tc_14_tc_23_tc_90_delete_item_descendants_and_unknown_id`](crates/hausteich-server/tests/intake_search.rs#L1852) | [TC-293](https://github.com/pihme/ragite/blob/main/TESTSPEC.md#req-108) |
| RAGITE-4: Caller-supplied chunkers | REQ-109 | No Hausteich test: Hausteich uses RAGite's built-in cutters; custom chunkers are covered by the RAGite contract test. | [TC-294](https://github.com/pihme/ragite/blob/main/TESTSPEC.md#req-109) |
| RAGITE-5: Built-in cutters are reusable | REQ-110 | [`crates/hausteich-server/src/search/ragite.rs`](crates/hausteich-server/src/search/ragite.rs):<br>[`tc_59_uses_ragite_builtin_cutters_for_all_formats`](crates/hausteich-server/src/search/ragite.rs#L570)<br><br>[`crates/hausteich-server/tests/intake_search.rs`](crates/hausteich-server/tests/intake_search.rs):<br>[`tc_16_tc_59_tc_60_all_formats_and_title_context`](crates/hausteich-server/tests/intake_search.rs#L581) | [TC-295](https://github.com/pihme/ragite/blob/main/TESTSPEC.md#req-110) |
| RAGITE-6: Caller chunks keep their boundaries | REQ-111 | No Hausteich test: Hausteich does not supply pre-cut chunks; caller-supplied chunk boundaries are covered by the RAGite contract test. | [TC-296](https://github.com/pihme/ragite/blob/main/TESTSPEC.md#req-111) |
| RAGITE-7: Item context travels with each chunk | REQ-112 | [`crates/hausteich-server/src/search/ragite.rs`](crates/hausteich-server/src/search/ragite.rs):<br>[`tc_60_title_context_heading_path_and_offsets`](crates/hausteich-server/src/search/ragite.rs#L681)<br><br>[`crates/hausteich-server/tests/intake_search.rs`](crates/hausteich-server/tests/intake_search.rs):<br>[`tc_16_tc_59_tc_60_all_formats_and_title_context`](crates/hausteich-server/tests/intake_search.rs#L581) | [TC-297](https://github.com/pihme/ragite/blob/main/TESTSPEC.md#req-112) |
| RAGITE-8: Heading paths and metadata survive | REQ-113 | [`crates/hausteich-server/src/search/ragite.rs`](crates/hausteich-server/src/search/ragite.rs):<br>[`tc_59_uses_ragite_builtin_cutters_for_all_formats`](crates/hausteich-server/src/search/ragite.rs#L570)<br>[`tc_60_title_context_heading_path_and_offsets`](crates/hausteich-server/src/search/ragite.rs#L681)<br><br>[`crates/hausteich-server/tests/intake_search.rs`](crates/hausteich-server/tests/intake_search.rs):<br>[`tc_16_tc_59_tc_60_all_formats_and_title_context`](crates/hausteich-server/tests/intake_search.rs#L581) | [TC-298](https://github.com/pihme/ragite/blob/main/TESTSPEC.md#req-113) |
| RAGITE-9: Multilingual model for the first cut | REQ-114 | [`crates/hausteich-server/src/search/ragite.rs`](crates/hausteich-server/src/search/ragite.rs):<br>[`tc_61_builtin_model_descriptor_and_ragite_meta`](crates/hausteich-server/src/search/ragite.rs#L804)<br><br>[`crates/hausteich-server/tests/intake_search.rs`](crates/hausteich-server/tests/intake_search.rs):<br>[`tc_61_model_descriptor_and_sqlite_persistence`](crates/hausteich-server/tests/intake_search.rs#L770)<br>[`tc_66_tc_67_tc_93_multilingual_search_without_auth_or_llm`](crates/hausteich-server/tests/intake_search.rs#L463)<br><br>[`crates/hausteich-acceptance/tests/first_cut.rs`](crates/hausteich-acceptance/tests/first_cut.rs):<br>[`tc_01_tc_03_tc_72_tc_73_tc_74_tc_75_tc_79_tc_91_tc_92_tc_93_tc_94_tc_96_tc_97_first_cut_end_to_end`](crates/hausteich-acceptance/tests/first_cut.rs#L139) | [TC-299](https://github.com/pihme/ragite/blob/main/TESTSPEC.md#req-114) |
| RAGITE-10: Cutoff follows the model | REQ-115 | [`crates/hausteich-server/src/search/ragite.rs`](crates/hausteich-server/src/search/ragite.rs):<br>[`tc_61_builtin_model_descriptor_and_ragite_meta`](crates/hausteich-server/src/search/ragite.rs#L804)<br>[`tc_17_tc_92_replacement_drops_old_only_token_from_search`](crates/hausteich-server/src/search/ragite.rs#L1083)<br><br>[`crates/hausteich-server/tests/intake_search.rs`](crates/hausteich-server/tests/intake_search.rs):<br>[`tc_61_model_descriptor_and_sqlite_persistence`](crates/hausteich-server/tests/intake_search.rs#L770)<br>[`tc_17_tc_92_replacement_drops_old_only_token_from_search`](crates/hausteich-server/tests/intake_search.rs#L1473)<br>[`tc_66_tc_67_tc_93_multilingual_search_without_auth_or_llm`](crates/hausteich-server/tests/intake_search.rs#L463) | [TC-300](https://github.com/pihme/ragite/blob/main/TESTSPEC.md#req-115) |
| RAGITE-11: Full-text search for the target languages | REQ-116 | [`crates/hausteich-server/tests/intake_search.rs`](crates/hausteich-server/tests/intake_search.rs):<br>[`tc_66_tc_67_tc_93_multilingual_search_without_auth_or_llm`](crates/hausteich-server/tests/intake_search.rs#L463)<br><br>[`crates/hausteich-acceptance/tests/first_cut.rs`](crates/hausteich-acceptance/tests/first_cut.rs):<br>[`tc_01_tc_03_tc_72_tc_73_tc_74_tc_75_tc_79_tc_91_tc_92_tc_93_tc_94_tc_96_tc_97_first_cut_end_to_end`](crates/hausteich-acceptance/tests/first_cut.rs#L139)<br><br>Partial coverage: the Hausteich tests search in all four languages and check uppercase German and Portuguese queries; they do not check accent-free queries for accented words. | [TC-301](https://github.com/pihme/ragite/blob/main/TESTSPEC.md#req-116) |
| RAGITE-12: Hybrid search without a language model | REQ-117 | [`crates/hausteich-server/tests/intake_search.rs`](crates/hausteich-server/tests/intake_search.rs):<br>[`tc_66_tc_67_tc_93_multilingual_search_without_auth_or_llm`](crates/hausteich-server/tests/intake_search.rs#L463)<br>[`tc_65_grouped_hits_passages_scores_and_metadata`](crates/hausteich-server/tests/intake_search.rs#L344)<br><br>[`crates/hausteich-acceptance/tests/first_cut.rs`](crates/hausteich-acceptance/tests/first_cut.rs):<br>[`tc_01_tc_03_tc_72_tc_73_tc_74_tc_75_tc_79_tc_91_tc_92_tc_93_tc_94_tc_96_tc_97_first_cut_end_to_end`](crates/hausteich-acceptance/tests/first_cut.rs#L139) | [TC-302](https://github.com/pihme/ragite/blob/main/TESTSPEC.md#req-117) |
| RAGITE-13: Caller-defined fields in results and filters | REQ-118 | [`crates/hausteich-server/tests/intake_search.rs`](crates/hausteich-server/tests/intake_search.rs):<br>[`tc_64_six_filters_narrow_candidates_before_ranking`](crates/hausteich-server/tests/intake_search.rs#L130)<br>[`tc_65_grouped_hits_passages_scores_and_metadata`](crates/hausteich-server/tests/intake_search.rs#L344) | [TC-303](https://github.com/pihme/ragite/blob/main/TESTSPEC.md#req-118) |
| RAGITE-14: Chunk-level and grouped document-level hits | REQ-119 | [`crates/hausteich-server/tests/intake_search.rs`](crates/hausteich-server/tests/intake_search.rs):<br>[`tc_65_grouped_hits_passages_scores_and_metadata`](crates/hausteich-server/tests/intake_search.rs#L344)<br><br>Partial coverage: Hausteich tests the grouped document-level results it uses; chunk-level results are covered by the RAGite contract test. | [TC-304](https://github.com/pihme/ragite/blob/main/TESTSPEC.md#req-119) |
| RAGITE-15: Replacing and removing an item is atomic | REQ-120 | [`crates/hausteich-server/src/search/ragite.rs`](crates/hausteich-server/src/search/ragite.rs):<br>[`tc_63_search_core_uses_host_transaction_and_never_commits`](crates/hausteich-server/src/search/ragite.rs#L894)<br>[`tc_12_tc_17_tc_63_tc_92_search_core_replaces_chunks_with_stable_doc_id`](crates/hausteich-server/src/search/ragite.rs#L982)<br>[`replace_preserves_doc_id_and_replaces_chunks`](crates/hausteich-server/src/search/ragite.rs#L1196)<br><br>[`crates/hausteich-server/tests/intake_search.rs`](crates/hausteich-server/tests/intake_search.rs):<br>[`tc_12_tc_14_tc_17_tc_90_tc_92_replacement_replaces_all_fields_and_chunks`](crates/hausteich-server/tests/intake_search.rs#L1648)<br>[`tc_17_tc_92_replacement_drops_old_only_token_from_search`](crates/hausteich-server/tests/intake_search.rs#L1473)<br>[`tc_14_tc_23_tc_90_delete_item_descendants_and_unknown_id`](crates/hausteich-server/tests/intake_search.rs#L1852)<br>[`tc_23_failed_delete_keeps_item_and_chunks`](crates/hausteich-server/tests/intake_search.rs#L2027)<br><br>[`crates/hausteich-server/src/storage.rs`](crates/hausteich-server/src/storage.rs):<br>[`tc_30_tc_31_failed_write_rolls_back_previous_item_and_chunks`](crates/hausteich-server/src/storage.rs#L2340)<br><br>[`crates/hausteich-acceptance/tests/first_cut.rs`](crates/hausteich-acceptance/tests/first_cut.rs):<br>[`tc_01_tc_03_tc_72_tc_73_tc_74_tc_75_tc_79_tc_91_tc_92_tc_93_tc_94_tc_96_tc_97_first_cut_end_to_end`](crates/hausteich-acceptance/tests/first_cut.rs#L139) | [TC-305](https://github.com/pihme/ragite/blob/main/TESTSPEC.md#req-120) |
| RAGITE-16: Writer connections and concurrent searches | REQ-121 | [`crates/hausteich-server/tests/concurrency.rs`](crates/hausteich-server/tests/concurrency.rs):<br>[`tc_30_tc_84_tc_95_search_during_host_write_transaction_sees_committed_state`](crates/hausteich-server/tests/concurrency.rs#L66)<br>[`tc_30_tc_31_tc_95_concurrent_imap_writers_and_searches`](crates/hausteich-server/tests/concurrency.rs#L181)<br>[`tc_31_concurrent_http_writers_serialize_same_item`](crates/hausteich-server/tests/concurrency.rs#L330)<br><br>[`crates/hausteich-server/src/storage.rs`](crates/hausteich-server/src/storage.rs):<br>[`tc_30_tc_84_tc_95_search_during_open_write_transaction_sees_only_committed_state`](crates/hausteich-server/src/storage.rs#L2237)<br>[`tc_31_write_retries_on_sqlite_busy_until_lock_releases`](crates/hausteich-server/src/storage.rs#L2419)<br>[`tc_31_busy_error_reported_after_retries_exhausted`](crates/hausteich-server/src/storage.rs#L2490)<br>[`tc_31_multiple_writer_connections_serialize_updates`](crates/hausteich-server/src/storage.rs#L2548)<br><br>[`crates/hausteich-server/tests/storage.rs`](crates/hausteich-server/tests/storage.rs):<br>[`tc_08_tc_96_sqlite_schema_wal_and_persistence`](crates/hausteich-server/tests/storage.rs#L15)<br><br>[`crates/hausteich-server/src/api.rs`](crates/hausteich-server/src/api.rs):<br>[`tc_31_busy_error_maps_to_retryable_service_unavailable`](crates/hausteich-server/src/api.rs#L1069) | [TC-306](https://github.com/pihme/ragite/blob/main/TESTSPEC.md#req-121) |
| RAGITE-17: Text-only formats from Hausteich | REQ-122 | [`crates/hausteich-server/src/search/ragite.rs`](crates/hausteich-server/src/search/ragite.rs):<br>[`tc_59_uses_ragite_builtin_cutters_for_all_formats`](crates/hausteich-server/src/search/ragite.rs#L570)<br>[`tc_60_title_context_heading_path_and_offsets`](crates/hausteich-server/src/search/ragite.rs#L681)<br><br>[`crates/hausteich-server/tests/intake_search.rs`](crates/hausteich-server/tests/intake_search.rs):<br>[`tc_16_tc_59_tc_60_all_formats_and_title_context`](crates/hausteich-server/tests/intake_search.rs#L581)<br>[`tc_13_tc_14_tc_16_tc_19_intake_validation_parent_and_privacy`](crates/hausteich-server/tests/intake_search.rs#L2390) | [TC-307](https://github.com/pihme/ragite/blob/main/TESTSPEC.md#req-122) |
| RAGITE-18: Docling documents from docling-serve | REQ-123 | [`crates/hausteich-server/src/search/ragite.rs`](crates/hausteich-server/src/search/ragite.rs):<br>[`tc_59_uses_ragite_builtin_cutters_for_all_formats`](crates/hausteich-server/src/search/ragite.rs#L570)<br>[`tc_60_title_context_heading_path_and_offsets`](crates/hausteich-server/src/search/ragite.rs#L681)<br><br>[`crates/hausteich-server/tests/intake_search.rs`](crates/hausteich-server/tests/intake_search.rs):<br>[`tc_16_tc_59_tc_60_all_formats_and_title_context`](crates/hausteich-server/tests/intake_search.rs#L581)<br><br>Partial coverage: Hausteich uses synthetic Docling documents; fixtures produced by docling-serve v1.43.0 are covered by the RAGite contract test. | [TC-308](https://github.com/pihme/ragite/blob/main/TESTSPEC.md#req-123) |
| RAGITE-19: Later Rinnsale need no core change | REQ-124 | [`crates/hausteich-server/tests/intake_search.rs`](crates/hausteich-server/tests/intake_search.rs):<br>[`tc_16_tc_59_tc_60_all_formats_and_title_context`](crates/hausteich-server/tests/intake_search.rs#L581)<br>[`tc_65_grouped_hits_passages_scores_and_metadata`](crates/hausteich-server/tests/intake_search.rs#L344)<br>[`tc_02_tc_11_tc_15_tc_68_deliver_and_get_item_with_all_fields`](crates/hausteich-server/tests/intake_search.rs#L2548)<br>[`tc_64_six_filters_narrow_candidates_before_ranking`](crates/hausteich-server/tests/intake_search.rs#L130)<br><br>Partial coverage: these tests use the supported formats and caller-owned fields through the common intake interface; there are no dedicated tests for the folder and paperless-ngx Rinnsale yet. | [TC-309](https://github.com/pihme/ragite/blob/main/TESTSPEC.md#req-124) |
