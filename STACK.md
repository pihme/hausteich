# Stack

Assumptions about how Hausteich is built. Each line says where it comes from: **decided** by the owner, **assumed** as a starting point, or **open**. Change this file when one of them changes.

## Shape

| Assumption | Status |
| --- | --- |
| Hausteich is headless. It has no user interface. | decided |
| It is passive. It never reaches out to a mailbox, an archive or a folder; a Rinnsal brings the data. It does not call a Rinnsal either: a Rinnsal that can hand out originals stays connected and waits to be asked. | decided for sources, assumed for Rinnsale |
| It talks REST over HTTP, for intake and for queries (SPEC.md). | decided |
| The search and index core sits behind an internal boundary and can be replaced without changing the intake, query or MCP interfaces. | decided |
| An MCP server is a thin adapter in front of the query interface, a separate small process in this repository. Hausteich itself stays REST only. | assumed |
| It runs on the owner's home server and is reached inside the home network only. | decided |

## Search core: RAGite (first implementation, replaceable)

| Assumption | Status |
| --- | --- |
| The search and index core sits behind an internal boundary and can be replaced without changing the intake, query or MCP interfaces. | decided |
| [RAGite](https://github.com/pihme/ragite) is the first implementation: SQLite as the store, embeddings on the CPU, hybrid search (vector plus full text), a link from every hit back to its document and position. | decided |
| One SQLite file holds everything. No other database. | assumed |
| Embeddings are computed locally, by the model built into the RAGite build. | decided |
| Chunking belongs to Hausteich. RAGite's built-in cutters are reused where they suffice; a small chunker change can be made in RAGite, a large change or a new cutter in Hausteich. RAGite's built-in chunk length, overlap and heading rules are not binding for Hausteich. | decided |

### What RAGite has to change for this

The derived requirements are in [RAGITE.md](RAGITE.md). Existing RAGite issues, including #117, #108, #154, #155, #156, #157 and #158, are informative; all RAGite requirements may be reopened when the derived spec is consolidated there.

### Consequences and risks

| Point | Status |
| --- | --- |
| Hausteich's server is written in Rust. RAGite has to be usable as a Rust library inside that process. | decided |
| The first cut needs a multilingual embedding model covering English, German, Spanish and Portuguese. RAGite's built-in potion-retrieval-32M is English, so Hausteich uses its own build with another model. Candidate: potion-multilingual-128M (101 languages, MIT); model selection is open. | decided for the first cut; model open |
| Vector search in RAGite goes through sqlite-vec, which as far as known compares against every stored vector. With 10 GB of mail that may be one to three million chunks. There is no performance target and no measurement commitment in the spec; the owner tests on his machine. If RAGite is not good enough, it is replaced. | accepted risk |
| Hausteich is RAGite's reference user. What it needs is collected in [RAGITE.md](RAGITE.md). | decided |
| Until a Rust embedding layer with caller-supplied chunkers exists, Hausteich uses RAGite's built-in cutters through the formats it already sends, and moves chunking when that layer is there. | assumed |

## Language model

| Assumption | Status |
| --- | --- |
| Search works without a language model. A model is an optional layer in the application, for turning a question into queries and for summing up hits. | assumed |
| A model is reached through an OpenAI-compatible endpoint: local if the hardware allows, otherwise an own key limited to chosen models (zero retention, EU). | decided |
| Every source carries a privacy level. Nothing acts on it yet; later it can select the endpoint. | assumed |

## Rinnsale

| Assumption | Status |
| --- | --- |
| A Rinnsal is its own small process, one directory each in this repository, with its own release artifact where needed. | decided |
| There are three to start with: IMAP mailboxes, folders on a computer, and the paperless-ngx archive. paperless-ngx stays as the archive and is fed from, not replaced. | decided |
| A Rinnsal knows its source and nothing about the index. It speaks only the intake interface, and it holds the credentials for its source. | assumed |
| A Rinnsal turns its source into text. Hausteich never sees a PDF or an office file. | assumed |
| A Rinnsal makes up the external id of each item and may store a URL or path with it to find the original again. Hausteich stores both and interprets neither. | decided |
| An application gets an original through Hausteich and the Rinnsal. A Rinnsal may be offline; then only the stored text is available. Hausteich keeps no originals. | decided |
| Language per Rinnsal. | open; one toolchain for everything would be simplest |

## Extraction service

| Assumption | Status |
| --- | --- |
| Text from PDFs and office files comes from a service: a Rinnsal sends a document there and gets a Docling document back, which it delivers to the pond in the Docling format RAGite already cuts. | decided |
| Pictures are removed from a Docling document before it is passed on. The pond holds text only. | decided |
| Text on pictures is read by the same service (OCR): inside documents, in picture files, and in pictures that come with a mail. A picture with text becomes an item of its own and can be handed out as an original. | decided |
| The service is taken off the shelf: [docling-serve](https://github.com/docling-project/docling-serve), the Docling project's own API server, with a CPU container image. | assumed, not tried |
| It runs on the home server, next to Hausteich, and is not part of this repository. | assumed |

To check before relying on it: that its JSON output is the serialized Docling document RAGite accepts (RAGite checks `schema_name` and ignores the version), which endpoints and which API key header the current release has, how long a conversion takes on four CPU cores, with and without text recognition for scans, how the service is asked to leave pictures out, and which languages its text recognition covers. RAGite's side of this is [ragite#157](https://github.com/pihme/ragite/issues/157).

## Not set up yet

License, AGENTS.md, team rules and labels from presets, CI, releases.
