# RAGite requirements derived from Hausteich

Status: consolidated. These requirements are recorded in RAGite's `SPEC.md` as `REQ-106` through `REQ-124`; the shape decisions are recorded as `REQ-125` through `REQ-144`. RAGite issues #108, #117, #156, #157 and #158 are closed; open issues are #154, #155, #168, #182 and #201.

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
