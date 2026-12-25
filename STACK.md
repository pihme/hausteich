# Stack

Assumptions about how Hausteich is built. Each line says where it comes from: **decided** by the owner, **assumed** as a starting point, or **open**. Change this file when one of them changes.

## Shape

| Assumption | Status |
| --- | --- |
| Hausteich serves an owner-facing admin web UI on the local network. It has no search or query UI. | decided |
| The admin UI has no login in the first cut. | decided |
| It is passive. It never reaches out to a mailbox, an archive or a folder; a Rinnsal brings the data. It does not call a Rinnsal either: a Rinnsal that can hand out originals stays connected and waits to be asked. | decided for sources, assumed for Rinnsale |
| It talks REST over HTTPS (TLS), for intake and for queries, and serves the admin UI over HTTPS (SPEC.md). | decided |
| An MCP server is a thin adapter in front of the query interface, a separate small process in this repository. Hausteich stays REST plus the admin UI. | assumed |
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
| Every item carries a privacy level. Nothing acts on it yet; later it can select the endpoint. | assumed |

## Rinnsale

| Assumption | Status |
| --- | --- |
| A Rinnsal is its own small long-running process, one directory each in this repository, with its own release artifact where needed. | decided |
| A Rinnsal registers itself, waits for owner approval, and exits if denied. One process may register several sources; for example, one IMAP Rinnsal may serve several mailboxes. | decided |
| There are three to start with: IMAP mailboxes, folders on a computer, and the paperless-ngx archive. paperless-ngx stays as the archive and is fed from, not replaced. | decided |
| A Rinnsal knows its sources and nothing about the index. To Hausteich it speaks the registration, intake, item-list and fetch interfaces; it also uses the Docling conversion and OCR processes. It holds the credentials for its sources. | assumed |
| A Rinnsal turns its sources into text. Hausteich never sees a PDF or an office file. | assumed |
| A Rinnsal makes up the external id of each item and may store a URL or path with it to find the original again. Hausteich stores both and interprets neither. | decided |
| An application gets an original through Hausteich and the Rinnsal. A Rinnsal is long-running and expected to be online while it runs, to hand out originals. It is offline when its process stops, its computer is off or it cannot reach Hausteich; then the dashboard shows it offline, original fetches fail, and only the stored text is available. Hausteich keeps no originals. | decided |
| Language per Rinnsal. | open; one toolchain for everything would be simplest |

## Docling conversion and OCR

| Assumption | Status |
| --- | --- |
| Docling conversion is a separate process, not part of a Rinnsal or Hausteich: a Rinnsal sends a PDF or office file there and gets a Docling document back, which it delivers to the pond in the Docling format RAGite already cuts. | decided |
| Pictures are removed from a Docling document by the Rinnsal before it is passed on. The Docling conversion process may also drop pictures it finds in a PDF. The pond holds text only. | decided |
| OCR is a separate process, not part of a Rinnsal or Hausteich. A Rinnsal sends pictures to it; the Docling conversion process uses it for scanned pages and pictures inside documents. A picture with at least 15 words of recognised text becomes an item of its own and can be handed out as an original. | decided; implementation open |
| Mail attachments are fed by default. A supported non-image attachment becomes an item when Docling conversion succeeds; a picture becomes an item when OCR recognises at least 15 words. Unsupported attachments stay in the manifest only. | decided |
| Attachment relevance uses converted or OCR text only. There is no cross-message deduplication; a more sophisticated classifier is not part of the first cut. | decided |
| The Docling conversion process is taken off the shelf: [docling-serve](https://github.com/docling-project/docling-serve), the Docling project's own API server, with a CPU container image. | assumed, not tried |
| Both processes run on the home server, next to Hausteich, and are not part of this repository. | assumed |

To check before relying on it: that its JSON output is the serialized Docling document RAGite accepts (RAGite checks `schema_name` and ignores the version), which endpoints and which API key header the current release has, how long a conversion takes on four CPU cores, with and without OCR for scans, how the process is asked to leave pictures out, and which languages the OCR process covers. RAGite's side of this is [ragite#157](https://github.com/pihme/ragite/issues/157).

## Not set up yet

License, AGENTS.md, team rules and labels from presets, CI, releases.
