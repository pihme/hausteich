# Hausteich

Working title. A private store for one household's own data, the small counterpart of a data lake: the pond by the house. Part of [Doce Lar](https://github.com/pihme/doce-lar).

Status: the tracer bullet is implemented: HTTPS with a self-signed certificate, Rinnsal registration and owner approval in the admin UI, the owner dashboard and original-fetch status, item intake with chunking/indexing, versioned replacement, deletion with parent cascade, paged item listing, item reads, the copies read across sources, search, WAL-mode SQLite storage with concurrent searches and writer connections, the original fetch path, atomic Rinnsal and source revocation, and the stdio MCP adapter. The IMAP Rinnsal registers one or more mailboxes as sources, performs incremental sync of message bodies, metadata and an attachment tree (text files, forwarded messages, archive members, Docling-converted PDFs and office files, and pictures whose OCR reading holds at least 15 words as child items), and while it runs holds a fetch long-poll open for each source so it can return the raw message or the part read-only. It compares each mailbox with the pond's paged item list, delivers only new or changed messages, patches a flag change onto the stored item in place without fetching the body, updates moved messages in place and removes messages that disappeared. The folder Rinnsal registers one configured folder root per source of kind `file`, walks each root read-only under its configured skip rules (dot components, a directory blacklist, skip names, devices, sockets and fifos), follows symlinks within the walk, delivers text files and Docling-converted PDFs and office files, and holds a fetch long-poll so it can return a file's original by walking its id from the root. The paperless-ngx Rinnsal registers one document archive as a source of kind `document`, delivers each visible document's extracted text and the names of its correspondent, tags, storage path and document type, and holds a fetch long-poll so it can return the uploaded file.

## What it is

Hausteich is passive. It has an owner-facing admin web UI for approving Rinnsale and watching the pond, but no search UI. It takes in what it is handed, indexes it, and answers search queries. It does not read mailboxes, document archives or folders itself.

- **Sources** are where the data lives: a mailbox, a document archive, a folder on a computer.
- A **Rinnsal** (German for trickle; plural Rinnsale) is a long-running helper process that draws from one or more sources and fills the pond. Rinnsale live in this repository, one directory each.
- **Applications** ask the pond. The search interface lives in the application, not in Hausteich.

## First goal

Find an old mail or document by describing it. Three Rinnsale, built in this order: one for IMAP mailboxes, one for folders on a computer, one for the paperless-ngx archive. They fill the pond through one intake interface; an existing MCP client is the first application. Details: [SPEC.md](SPEC.md), formal requirements: [SPEC-formal.md](SPEC-formal.md), assumptions: [STACK.md](STACK.md), derived RAGite requirements: [RAGITE.md](RAGITE.md), glossary: [GLOSSARY.md](GLOSSARY.md).

## Principles

- Embeddings are computed locally.
- A language model is optional and sits on top of the search. It is reached through an OpenAI-compatible endpoint, so it can be local or a chosen provider, later possibly a different one per privacy level.
- An AI that reads the pond only reads. It has no tool that sends anything.

## Requirements

The server and Rinnsale are Rust. The toolchain and build/test environment is the Nix reference environment in `nix/reference-env`; use it for every build and test.

The workspace under `crates/` has:

- `crates/hausteich-server` — the HTTPS server, admin UI and SQLite storage.
- `crates/hausteich-client` — the pinned HTTPS client used by the server, Rinnsale, the MCP adapter and tests (SHA-256 certificate pinning, registration polling, item delivery, paged item listing, deletion, item reads, the copies read, search and original fetch long-poll/delivery/error protocol).
- `crates/hausteich-rinnsal` — the library every Rinnsal calls: the Docling conversion client (one file in flight per process), the page counter and wait budget, the archive opener (declared size versus bytes read), the conversion seam, content hashing, the pond-answer classification, the comparison with the pond list (whether a stored item is current for a part the walk listed, and which stored ids are gone), the fetch long-poll (one open poll per source across an original delivery, a task that arrives on it queued with the next poll opened at once, and no second idle poll), and the state-file write (a missing file is no stored state; a new directory is mode `0700` and the file is mode `0600`; the bytes land in a temporary file and replace the previous file by rename). A Rinnsal keeps only the walk of its own sources, including the record it stores: it supplies how it opens and reads its own source's poll and how it hands out an original.
- `crates/hausteich-rinnsal-folder` — the long-running folder Rinnsal binary. One process per computer; each configured root is one source of kind `file` named after the computer and the root. It walks roots read-only under the configured skip rules, delivers text files as `text/plain`, `text/markdown` or `text/html`, PDFs and office files as their Docling document, and folder archives as their member list with the qualifying members as items under them, and holds the per-source fetch long-poll while running to hand out a file's original by walking its id from the root under the current rules.
- `crates/hausteich-rinnsal-imap` — the long-running IMAP Rinnsal binary. It proposes its mailboxes as sources, polls for approval, stores source tokens locally, reads configured IMAP folders read-only, delivers message bodies, metadata and the attachment tree to Hausteich, and holds the per-source fetch long-poll while running to hand out raw messages as `message/rfc822` and attachment originals as their own bytes and media type.
- `crates/hausteich-rinnsal-paperless` — the long-running paperless-ngx Rinnsal binary. It proposes one archive as one `document` source, polls for approval, stores the source token locally, reads the archive's documents through its HTTP API with a token (read-only, nothing written back), delivers one item per document with its extracted text, metadata and content hash, and holds the fetch long-poll while running to hand out each document's uploaded file.
- `crates/hausteich-mcp` — the separate stdio MCP adapter binary offering `search`, `get_item` and `get_original` over the query interface.
- `crates/hausteich-mock-imap` — the synthetic read-only IMAP mailbox shared by the IMAP Rinnsal tests and the acceptance suite. It can hold a body fetch, release it, count the body fetches that are waiting, wait until it is idle, set UIDVALIDITY and count connections. It depends on neither the pond nor a Rinnsal.
- `crates/hausteich-acceptance` — the offline first-cut acceptance suite that assembles the server, admin UI, IMAP Rinnsal, MCP adapter and the shared synthetic IMAP mailbox. The paperless stand-in stays in this crate. The acceptance library does not depend on the server.
- `crates/hausteich-test-pond` — a test-only crate that starts the pond, approves a registration and reads the dashboard online and last-item-change markers over HTTPS. The folder, paperless, IMAP, acceptance, MCP and server tests start the pond through it. Other crates depend on it only from tests.


## Getting started

```bash
git clone https://github.com/pihme/hausteich.git
cd hausteich
nix develop ./nix/reference-env -c cargo fetch --locked
nix develop ./nix/reference-env -c ./scripts/fetch-ragite-model.sh
nix develop ./nix/reference-env -c cargo test --workspace
```

### Run the first-cut acceptance suite

The first-cut acceptance suite runs the real assembled stack end to end with synthetic fixtures and a mock IMAP server — no real accounts, tokens or external services:

```bash
nix develop ./nix/reference-env -c cargo test -p hausteich-acceptance
```

It registers and approves (or denies) a Rinnsal through the admin UI, syncs a mailbox with the IMAP Rinnsal, searches in English, German, Spanish and Portuguese, checks changed and deleted items, fetches originals with the Rinnsal running and stopped (including `503`/`410` and the non-fallback rule), verifies dashboard metrics and online status, exercises all three MCP tools through the adapter, and revokes a single source and a whole Rinnsal. The test names cite the TESTSPEC cases (TC-1, TC-3, TC-9, TC-72..75, TC-79, TC-91..94, TC-96 and TC-97).

Run the server:

```bash
nix develop ./nix/reference-env -c cargo run -p hausteich-server -- \
  --data-dir ./hausteich-data --listen 0.0.0.0:8443
```

On first start the server generates a self-signed certificate and prints its URL and SHA-256 fingerprint. The admin UI is served at `https://<host>:8443/`; the browser accepts the self-signed warning once. Rinnsale are configured with the server URL and the certificate fingerprint and pin it.

### Run the IMAP Rinnsal

Write a JSON config file with the Hausteich URL and certificate fingerprint, the state file and one or more IMAP mailboxes. Each mailbox entry is proposed as its own source with kind `mail`:

```json
{
  "server_url": "https://hausteich.local:8443",
  "fingerprint": "00:11:22:...",
  "rinnsal_name": "imap-home",
  "state_file": "./hausteich-rinnsal-imap/state.json",
  "poll_interval_ms": 500,
  "sync_interval_secs": 300,
  "docling": {
    "url": "http://docling.local:5001",
    "api_key": "docling-serve-api-key"
  },
  "mailboxes": [
    {
      "name": "Personal mailbox",
      "host": "imap.example.test",
      "port": 993,
      "tls": true,
      "username": "owner@example.test",
      "password": "app-password",
      "folders": ["INBOX", "Archive"]
    }
  ]
}
```

`folders` may be omitted or empty to enumerate all selectable folders with `LIST`. `tls` defaults to `true` and `port` to `993`. The config file contains IMAP credentials, so keep it readable only by its owner.

`docling` names the docling-serve process (4.4). The Rinnsal sends its `api_key` only to that process as `X-Api-Key`, never logs it and never sends it to Hausteich. Without `docling`, a PDF or office part stays in the attachment list and becomes no item.

```bash
nix develop ./nix/reference-env -c cargo run -p hausteich-rinnsal-imap -- \
  --config ./rinnsal-imap.json
```

On first start the process calls `POST /v1/registrations` and polls with the registration secret until the owner approves or denies it in the admin UI. On approval it stores each approved source id, name, kind and token in `state_file` (newly created state directories use mode `0700`, the state file uses mode `0600`; tokens are never logged). On denial it exits cleanly and does not retry. With an existing state file it skips registration.

Every sync reads configured folders with `EXAMINE` and fetches messages with `BODY.PEEK[]` (plus `LIST` when no folders are configured); it never sends commands that change, move or delete messages. It builds one snapshot across all configured folders, lists the pond's items page by page with `GET /v1/sources/{source}/items?after=...&limit=...`, delivers only new or changed items with `PUT /v1/sources/{source}/items/{id}`, patches a changed flag set with `PATCH /v1/sources/{source}/items/{id}` and deletes items that disappeared with authenticated `DELETE /v1/sources/{source}/items/{id}`. A second run with no mailbox changes delivers, patches and deletes nothing. A restarted process compares the mailbox flags with the pond's item list the same way, so it writes nothing when the stored flags already match. Messages are delivered with:
- `id` derived from the Message-ID (stable across folder moves), or a deterministic hash of the raw message when there is no Message-ID;
- `version` a function of the message's folder only, so a message that changes folder replaces its earlier pond item and its old text is no longer searchable, while a flag change leaves the version, the stored text and its chunks alone;
- HTML as `text/html` when present, otherwise plain text as `text/plain`, with quoted replies and signatures unchanged;
- subject as `title`, From as `author`, Date as ISO-8601 UTC `date`, folder as `container`, Message-ID as `locator`; mail `tags` stay empty, because the IMAP flags are not tags;
- `content_hash`, the lowercase hex SHA-256 of the raw message. Because the version is a function of the folder, an item stored before the hash existed is recognised as stored and receives its hash by patch: the sync reads that one body, sets `content_hash` and patches `fields.flags` in the same call, and keeps the stored version and text. A flag change on an item that already carries its hash patches `fields.flags` alone and fetches no body;
- `fields.recipients`, `fields.thread` (from `References`/`In-Reply-To`), `fields.attachments`, one entry per part with `name`, `media_type`, `size` and the `id` its item has: the parent's id, `~`, then the SHA-256 of the disambiguated name, and `fields.flags` (the IMAP flags). A changed flag set is compared with `fields.flags` on the item list, ignoring order, and sent as `{"fields": {"flags": [...]}}` only when it differs; that patch fetches no message body and rebuilds no chunks.

A delivered part becomes a child item with `role: attachment` and `parent`. A `text/plain`, `text/markdown` or `text/html` part keeps its type and any other `text/*` part is delivered as `text/plain`; an empty text part stays listed. A `message/rfc822` or `message/global` part is a forwarded message: an item with the nested message's own headers, text, recipients, thread and attachment list, whose attachments are its children. A zip, tar, `.tar.gz`, `.tar.bz2` or `.tar.xz` file (also `.tgz`, `.tbz2`, `.txz`) is an archive file: an item whose text is its member paths, opened one level, whose text members are its children. A PDF or an office file becomes an item when the Docling conversion process answers: the Rinnsal sends one file at a time to `POST /v1/convert/file/async`, waits 30 seconds per page (at least one minute, at most 20), and stores `document.json_content` with picture data removed as `application/vnd.docling.document+json`. A picture (`image/*` on a message or a forward, or a `.png`, `.jpg`, `.jpeg`, `.gif`, `.tif`, `.tiff`, `.webp` or `.bmp` member of an archive file) uses that same call with `to_formats=text` and the same OCR settings, waits the one-page budget (one minute) and becomes an item only when the reading in `document.text_content` holds at least 15 whitespace-separated words: its text is that reading as `text/plain`, the Docling document is dropped, and no picture bytes are stored. Fewer words, an error, a timeout or an unreachable process leaves the picture in the list, tried again on the next body read. A picture the mail only links to is never loaded. An attachment item's version is the SHA-256 of its decoded bytes and its `content_hash` is that same value, so an unchanged part is not converted again; an attachment that disappears from its parent is deleted, and message deletion already takes the whole tree. Each attachment item's original is its decoded bytes and media type.

The process stays running, repeats the incremental sync on `sync_interval_secs` and concurrently holds `GET /v1/sources/{source}/fetches` open for every approved source. When a fetch task arrives it reads only its own configured mailbox, read-only (`EXAMINE` and `BODY.PEEK[]`). A mailbox message is matched by recomputing its external id from the message rather than following the locator, and is delivered as the exact raw bytes, `message/rfc822`. An attachment item is read along the path of part names recorded when that mailbox message was planned: one MIME part, then, if it is an archive file, only that member, or, if it is a forwarded message, only that nested part. The attachment id is recomputed along the path and must match; the locator is the mailbox message's id, not a path of its own. When this process has no recorded place, that mailbox message is planned again and the part is taken from that plan. A part that is not in the message is gone. While the mailbox message stays at the same folder and UID, a repeated fetch is served from the content cache and does not read the part again. Missing messages are reported gone; messages above the 50 MB limit are reported too large. If the connection drops it retries while the process runs; stopping the process closes the call and makes the source offline. Pass `--once` to run one sync pass and exit (no fetch service). CLI options can override the config: `--server-url`, `--fingerprint`, `--name`, `--state-file`, `--poll-interval-ms`, `--sync-interval-secs` and `--once`. Failed IMAP logins and rejected/revoked source tokens fail with clear errors without printing passwords or tokens.

### Run the folder Rinnsal

One folder Rinnsal process runs per computer. It names the computer and lists one or more roots; each root is proposed as one source of kind `file` named `<computer name> <root name>`, for example `laptop docs`. Its config is [`crates/hausteich-rinnsal-folder/config.example.json`](crates/hausteich-rinnsal-folder/config.example.json):

```json
{
  "computer_name": "laptop",
  "server_url": "https://hausteich.local:8443",
  "fingerprint": "00:11:22:...",
  "state_file": "./hausteich-rinnsal-folder/state.json",
  "poll_interval_ms": 500,
  "sync_interval_secs": 300,
  "roots": [{ "name": "docs", "path": "/home/owner/docs" }],
  "blacklist": ["GitHub"],
  "skip_names": ["id_rsa", "id_dsa", "id_ecdsa", "id_ed25519", "credentials.json", "secrets.json", ".pem", ".key", ".p12", ".pfx", ".kdbx", ".env"],
  "max_file_bytes": 25000000,
  "docling": { "url": "http://docling.local:5001", "api_key": "docling-serve-api-key" }
}
```

All of `computer_name`, `server_url`, `fingerprint`, `roots`, `blacklist`, `skip_names` and `max_file_bytes` are required: a missing config file, or a missing one of them, keeps the process from starting. The roots, the blacklist, the skip names and the size cap are data in the config; the example values above are not built into the code. `docling` names the docling-serve process as the IMAP Rinnsal's does; without it a PDF or office file leaves no item.

```bash
nix develop ./nix/reference-env -c cargo run -p hausteich-rinnsal-folder -- \
  --config ./rinnsal-folder.json
```

Registration, the state file and the `--once` mode work as for the IMAP Rinnsal; `--name` is not an option, because the registration name is `folder-<computer name>`. A root may be the home directory. A root of `/`, or a parent of the home directory, keeps the process from starting, and so does a root that is a symlink to one of those. A root that is a symlink is otherwise followed.

Each sync walks every root and decides what to skip:
- a path is skipped when any component's name starts with `.`, including everything under it;
- a `blacklist` entry skips a directory of that name, case-sensitively;
- a `skip_names` entry skips a file by exact name, and an entry that starts with `.` skips a file whose name ends with it, both without regard to case;
- devices, sockets and fifos are skipped; symlinks are followed, also out of the root, and the target is checked with the same rules. A cycle is walked once: a directory already on the walk's own path is not entered again. A symlink whose target is `/`, or a parent of the home directory, is skipped.

Each file the walk lets through is one item, and its id is the path below the root, with `/` between components. The title is the file name, the container is the directory below the root (empty for a file in the root), the date is the modification time as Unix seconds and the `locator` is the computer name, `://` and the walked path, as in `laptop://docs/reports/offer.pdf`. Author and tags stay empty; privacy stays `default`. The version is the SHA-256 of the file's bytes and `content_hash` is that same value. `fields.size` and `fields.modified` are the stored size and modification time: a later sync reads a file only when one of them differs from the stored value, or when the pond has no item for its id, so the same bytes keep the same version and are not converted again. A moved or renamed file is a new id, and the old id is deleted on the next sync. Every stored item the current rules would not deliver is deleted: a file that moved or vanished from the disk, a newly added blacklist entry, a newly added skip name, a lower `max_file_bytes`, or a root taken out of the config. The file stays on disk, and a rule taken out again delivers it again on a later sync. A file the sync could not read this time keeps its item and is tried again. A root taken out of the config keeps its source registered, because the state file holds its path: the Rinnsal still syncs that source and deletes its items with the token it holds, until the owner revokes the source.

What becomes an item:
- a `.txt`, `.log`, `.csv`, `.json` or `.xml` file is `text/plain`, a `.md` file is `text/markdown`, and a `.html` or `.htm` file is `text/html`, each decoded as UTF-8 with `U+FFFD` where the bytes are not UTF-8. A file with no extension is `text/plain` when it holds no NUL byte;
- a `.pdf`, `.doc`, `.docx`, `.xls`, `.xlsx`, `.ppt`, `.pptx`, `.odt`, `.ods`, `.odp` or `.rtf` file is sent to Docling as the IMAP Rinnsal sends a PDF, one file at a time, and its item's text is the converted `document.json_content` as `application/vnd.docling.document+json`;
- a `.png`, `.jpg`, `.jpeg`, `.gif`, `.tif`, `.tiff`, `.webp` or `.bmp` file is no item and is not sent to Docling or OCR;
- a `.zip`, `.tar`, `.tgz`, `.tar.gz`, `.tar.bz2`, `.tbz2`, `.tar.xz` or `.txz` file is a folder archive and an item at any size (see below), and an item stored under an archive's id stays as long as that archive's file is walked;
- any other file, an empty file, and a file over `max_file_bytes` are no item.

A file that cannot be read, and a PDF or office file Docling does not convert, leaves no item and is tried again on the next sync while the pond has none.

A folder archive is opened one level with the shared archive opener. Its own item's text is the member paths, one per line, in archive order, and `fields.attachments` lists the same members in the shape the IMAP Rinnsal uses. Opening stops after 1000 file members or a summed 200 MB, and a member above `max_file_bytes` is listed but not read. Each member that a loose file of that name would deliver as (`text/plain`, `text/markdown` or `text/html`, with at least one character) becomes an item under the archive: its id is the archive path, `/` and the member path, as in `docs/bundle.zip/notes/a.txt`; its parent is the archive, its role `attachment`, its title the member path, and its author, date, container, tags and privacy are the archive item's. An image, a member over `max_file_bytes`, a nested archive, a mail file (`.eml`, `.mbox`), a PDF or office file and every other type stay in the listing and are not delivered. An archive that cannot be read, including an encrypted one, is delivered with an empty listing. Deleting the archive item removes its members with it, and a member's own original is not served: a fetch for it is reported gone. Hausteich still refuses an archive original above 50 MB.

While the process runs it holds the fetch long-poll open for every source. An original fetch for a folder item walks the item's id from its root under the current rules, so it never opens the stored locator as a filesystem path: the file's own bytes come back, and an id that is now excluded, missing, or no longer a qualifying file is reported gone. Stopping the process makes its sources offline.

### Run the paperless-ngx Rinnsal

Write a JSON config file with the Hausteich URL and certificate fingerprint, the state file, the archive's base URL and the archive's API token. The archive is proposed as one source of kind `document`:

```json
{
  "server_url": "https://hausteich.local:8443",
  "fingerprint": "00:11:22:...",
  "rinnsal_name": "paperless",
  "state_file": "./hausteich-rinnsal-paperless/state.json",
  "poll_interval_ms": 500,
  "sync_interval_secs": 300,
  "paperless": {
    "url": "http://paperless.local:8000",
    "token": "paperless-api-token"
  }
}
```

`rinnsal-paperless.example.json` in the repository root is a complete file; its `sync_interval_secs` is 300. The file contains the archive's token, so keep it readable only by its owner: the Rinnsal never logs it and redacts it from its debug output.

```bash
nix develop ./nix/reference-env -c cargo run -p hausteich-rinnsal-paperless -- \
  --config ./rinnsal-paperless.json
```

On first start the process calls `POST /v1/registrations` with one source of kind `document` and polls until the owner approves or denies it in the admin UI. On approval it stores the source id, name, kind and token in `state_file` (mode `0600`, in a `0700` directory when it creates one). On denial it exits cleanly.

Every sync reads the archive read-only, with `Authorization: Token` and `GET` only, so nothing is written back:

- `GET /api/documents/?page=…&page_size=100&truncate_content=true` lists the documents the token can see; the trash is not listed. One item per document id: the item id is the document id, and the version is the document's `modified` time, so a replaced file replaces its item and an unchanged one is recognised without reading its text. A later sync delivers the document again when a correspondent, tag, storage path, or document type name changed or disappeared, even though `modified` did not.
- `GET /api/documents/{id}/` reads a document that needs delivering. Its `content` is the item's text as `text/plain`, including when it is empty; `title` is the title, the correspondent's name is `author` (empty when there is none), `created` is the date, the tag names are the tags, a storage path's name is the container (empty when there is none) and the document type's name is `fields.document_type`. A reference the archive answers `404` for has no name: the author or container is empty, that tag is left out, or `fields.document_type` is absent. That does not fail the sync, and the document is still delivered. The archive's own custom fields stay in the archive.
- `GET /api/documents/{id}/download/?original=true` reads the uploaded file, not the archive's generated PDF. It gives `content_hash`: the archive's `original_checksum` when that value is 64 hex characters, otherwise the SHA-256 of the upload.
- The item's `locator` is `{paperless.url}/documents/{id}/`. A later sync stores the locator for the configured URL even when `modified` did not change.

The documents are not sent to Docling: paperless-ngx has their text already, and no archive file is opened. Each sync lists the pond's items and delivers only new or changed documents; a document that leaves the visible list (trashed, deleted, or no longer visible to the token) is deleted from the pond, and a restored document is delivered again on the next sync.

The process stays running, repeats the sync on `sync_interval_secs` and concurrently holds `GET /v1/sources/{source}/fetches` open for the source through the shared long-poll in `crates/hausteich-rinnsal`. A fetch for a document in the visible list is answered with its uploaded file and its media type; a document that has left the list is answered gone. Files above the 50 MB limit are reported too large. Pass `--once` to run one sync pass and exit. CLI options can override the config: `--server-url`, `--fingerprint`, `--name`, `--state-file`, `--paperless-url`, `--paperless-token`, `--poll-interval-ms`, `--sync-interval-secs` and `--once`. A refused or revoked source token fails with a clear error naming the source, without printing the token.

### Run the MCP adapter

`hausteich-mcp` is a small separate process that speaks the Model Context Protocol over stdio (newline-delimited JSON-RPC 2.0: `initialize`/`notifications/initialized`, `ping`, `tools/list` and `tools/call`, with standard JSON-RPC protocol errors). It talks only to the configured Hausteich server over the same pinned TLS connection as the Rinnsale; it has no send tool and sends data nowhere else.

Configure the pinned server URL and certificate SHA-256 fingerprint with a JSON file, environment variables or CLI flags (CLI overrides environment, environment overrides file):

```json
{
  "server_url": "https://hausteich.local:8443",
  "fingerprint": "00:11:22:..."
}
```

```bash
nix develop ./nix/reference-env -c cargo run -p hausteich-mcp -- \
  --server-url https://hausteich.local:8443 --fingerprint 00:11:22:...
```

or pass the JSON file with `--config ./mcp.json`, or set `HAUSTEICH_MCP_CONFIG`, `HAUSTEICH_SERVER_URL` and `HAUSTEICH_FINGERPRINT`. MCP hosts usually launch it directly with `hausteich-mcp` as the command and those flags or environment variables. Protocol messages are the only stdout output; diagnostics go to stderr.

`tools/list` offers exactly three read-only tools:

- `search` takes the `POST /v1/search` body (`query`, optional `filters` and `limit`) and returns Hausteich's response unchanged as structured content (`{"hits": [...]}`) and JSON text.
- `get_item` takes `source` and `id`, calls `GET /v1/sources/{source}/items/{id}`, and returns the stored `text` and all fields unchanged.
- `get_original` takes `source` and `id` and calls `GET /v1/sources/{source}/items/{id}/original`. On `200` it returns structured content with the exact original bytes base64-encoded in `content_base64`, plus `media_type`, `title`, `extension`, `size`, `source` and `id` (title and identifiers come from the item metadata; extension is derived from the media type and title). On `503` it returns `isError: true` with structured `{"status": 503, "retry_after_seconds": <Retry-After>}`; on `410` it returns `isError: true` with structured `{"status": 410}`. It never falls back to stored text.

Tool call results include both `structuredContent` (the JSON object) and a matching JSON `content` text block.

Implemented HTTPS endpoints:

- `POST /v1/registrations` — propose a Rinnsal name and one or more sources; returns a registration id and secret.
- `GET /v1/registrations/{registration}` with `Authorization: Bearer <secret>` — answers `pending`, `approved` (with sources and source tokens) or `denied`.
- `PUT /v1/sources/{source}/items/{id}` with `Authorization: Bearer <source token>` — deliver an item with common fields (`content_hash` among them, stored as given) and custom `fields` (201 for a new id, 200 for the same version or a replacement). A new version replaces the stored text, all common and custom fields and chunks as a whole, keeping the same doc id. Attachments require a held `parent`.
- `PATCH /v1/sources/{source}/items/{id}` with `Authorization: Bearer <source token>` — update one stored item with any subset of the delivery attributes (omitted attributes stay, `fields` merges one level, an unknown item answers `404`, a body that is not a JSON object answers `422`). Sending `text`, `format` or `title` rebuilds the chunks; any other attribute, including `version`, `content_hash` and `fields`, leaves the text and the chunks alone.
- `GET /v1/sources/{source}/items/{id}` — read the stored text and all fields of one item. The read needs no token; a request that sends one must send this source's own, and a token Hausteich does not know answers `401`, another source's `403`.
- `GET /v1/sources/{source}/items/{id}/copies` — read-open (no token) list of the items that carry the same original bytes as this item: every item in every source whose `content_hash` is the same 64 hex characters, ignoring letter case, including the item asked about. Answers `{"items": [...]}`, each entry with `source`, `kind` (the source's kind: `mail`, `file` or `document`), `id`, `title`, `locator` and `parent`, an attribute the item does not have left absent. The list is computed for the request: nothing is stored on the items, nothing is rewritten when another copy appears, and items that share their bytes stay separate items in the pond. An item with no `content_hash`, or with any other stored value, is not a copies key and answers with itself alone; an unknown item or source answers `404`. The MCP adapter has no tool for it. A request that sends a token must send this source's own: a token Hausteich does not know answers `401`, another source's `403` (the copies listed may still belong to other sources).
- `GET /v1/sources/{source}/items/{id}/original` — read-open original fetch (no token). A request that sends a token must send this source's own (`401` unknown, `403` another source's), refused before the Rinnsal is asked. With the source's Rinnsal online, waits for its answer (default 10 seconds) and returns `200` with the raw original bytes and the delivered media type; originals up to 50 MB pass through and larger ones return `413` with a clear error. Offline or no answer within the timeout returns `503 Service Unavailable` with `Retry-After: 30` and no content; a reported gone original returns `410 Gone` with no content. It never falls back to stored text and Hausteich never stores or caches originals.
- `GET /v1/sources/{source}/fetches` with `Authorization: Bearer <source token>` — long-poll held open by the source's Rinnsal. While open the source is online; when it ends or the connection drops the source is offline (persisted with last seen for the dashboard). When an application asks for an original the call answers `200 application/json` with `{"fetch_id": "...", "id": "<external id>", "locator": "<stored locator or null>"}` and ends.
- `PUT /v1/sources/{source}/fetches/{fetch}` with `Authorization: Bearer <source token>` — answers one fetch from that same source. The fetch id must belong to the path source; another source's token or fetch id is rejected (`403`/`404`). See the wire format below; answers `204` on success.
- `DELETE /v1/sources/{source}/items/{id}` with `Authorization: Bearer <source token>` — remove the item, its chunks and the items that name it as `parent` (descendants); answers `204`, also for an unknown id.
- `GET /v1/sources/{source}/items?after={id}&limit={n}` — paged item list in id order; each entry carries `id`, `version`, `title`, `author`, `date`, `container`, `tags`, `privacy`, `role`, `parent`, `locator`, `content_hash` and `fields`, with an attribute the item does not have left absent. `text`, `format` and chunks are not part of an entry. `after` is exclusive by id; `limit` is 1 to 1000 and defaults to 100. Invalid limits answer `422`, an unknown source `404`. The list needs no token; a request that sends one must send the listed source's own, and a token Hausteich does not know answers `401`, another source's `403`.
- `POST /v1/search` — search with `query`, `filters` (`sources`, `kinds`, `author`, `after`, `before`, `container`) and `limit`; answers `{"hits": [...]}` with one grouped hit per item, up to three best passages, item score equal to best chunk score and all item metadata fields. The search needs no token; a request that sends one is checked against the filters: a token Hausteich does not know answers `401` whatever the filter says, and the token must be one of the sources named by `filters.sources` (`403` otherwise). A request that sends a token must name its source in `filters.sources`; with none it answers `403`.
- `GET /v1/tls-fingerprint` — the certificate SHA-256 fingerprint (also shown in the admin UI).
- `GET /` — owner-facing admin UI and dashboard over HTTPS (no login in the first cut, not a search UI): pending registrations, edit proposed source names and approve or deny; registered Rinnsale and sources with online/offline status, last seen, items, chunks, last item change, total SQLite size, search traffic and failed authentication attempts; revoke buttons for a Rinnsal and for each source.
- `POST /admin/registrations/{registration}` — admin form action endpoint (`action=approve|deny|revoke`).
- `POST /admin/registrations/{registration}/revoke` — revoke a Rinnsal: delete all its sources, items, chunks/search documents and tokens atomically, and remove the registration. The Rinnsal may register again; old tokens stop working. (Aliases: `POST /admin/rinnsale/{registration}/revoke` and `POST /admin/rinnsale/{registration}`.)
- `POST /admin/sources/{source}/revoke` — revoke one source of a multi-source Rinnsal: delete only that source's items, chunks/search documents and token atomically; the Rinnsal keeps its other sources and tokens. (Alias: `POST /admin/sources/{source}`.)

Admin UI POST routes share one cross-site check. This check is not an owner login and does not apply to `/v1`. A request with `Sec-Fetch-Site: cross-site` is rejected. When `Origin` is present it is accepted only if it is `https` plus the host the request was sent to, ignoring a trailing slash. When `Origin` is absent, the form must submit the `csrf_token` hidden field that the server mints once at startup and embeds in each admin form. A rejected admin POST is HTTP 403 and does not change state.

### Admin dashboard and revocation

The dashboard reads persisted source status from SQLite: a source is online while its `GET /v1/sources/{source}/fetches` long-poll is open, offline when the call ends or the connection drops, and every source is reset to offline on server restart while its last-seen timestamp is kept. Per source it shows the current item count, the chunk count through the search-core boundary, and the last item change (creation, update or deletion). The total SQLite database size is the main database file plus its `-wal` file; the transient `-shm` shared-memory index is not counted.

Search traffic is stored only as aggregate SQLite metrics: total search count and summed latency, displayed as count and average/total latency. Query text is never stored in metrics. Failed authentication attempts (bad or missing registration secrets, bad, missing, revoked or cross-source source tokens) are also stored as an aggregate count. The dashboard flushes any pending in-memory metric deltas before rendering, and searches never block or fail because an unrelated write transaction is in progress.

Revoking a source or a whole Rinnsal runs in one host-owned SQLite write transaction: it deletes the matching search documents and chunks through the search-core boundary, deletes the items and sources (including all child/attachment items), removes tokens, and for a whole Rinnsal removes the registration so the same Rinnsal can register freshly. Any open fetch long-poll or pending fetch for a revoked source is dropped. A failure rolls the whole revocation back, leaving items, chunks and tokens intact.

### Original fetch wire format

`GET /v1/sources/{source}/fetches` is held open with the source token. It answers JSON with the fetch id, the item's external id and the stored locator (which may be `null`), then ends so the Rinnsal reconnects with a new long-poll after handling the task.

For `PUT /v1/sources/{source}/fetches/{fetch}`:

- **Original bytes:** send the raw bytes as the request body with the original's media type in `Content-Type` (for IMAP messages, `message/rfc822`). The media type is returned unchanged on the original GET.
- **Gone / too large result:** send `Content-Type: application/vnd.hausteich.fetch-result+json` and a JSON body `{"status":"gone"}` or `{"status":"too_large","size":<bytes>}`. The server answers `410` or `413` to the waiting application; `PUT` itself still answers `204`.

The server also refuses original bodies above its configured limit with `413` and resolves the waiting original request with `413`. It never writes original bytes to SQLite. The library defaults are 10 seconds and 50 MB (`DEFAULT_FETCH_TIMEOUT`, `DEFAULT_MAX_ORIGINAL_BYTES`); tests can configure them with `FetchConfig` and `start_server_with_fetch_config`.

The search and index core sits behind Hausteich's internal boundary in `crates/hausteich-server/src/search`. Its RAGite adapter (`search/ragite.rs`) uses the [RAGite Rust library](https://pihme.github.io/ragite/rust/), pinned to [RAGite](https://github.com/pihme/ragite) 2.0.0 (git tag `ragite/v2.0.0`, commit `0bfa840295954166ffe862181a23b9a742d716e6`): RAGite's built-in cutters cut the four accepted formats, `ragite::Context::prepare` adds the item title as the outermost heading-path entry, and the built-in `potion-multilingual-128M` model from `ragite-models` computes embeddings locally on the CPU. The RAGite table stores the model descriptor (technical id, dimension 256 and cosine cutoff 0.75) in SQLite; this cutoff is calibrated, and the built-in default is 1.0. Grouped hybrid search uses RAGite's candidate filter for the six Hausteich pre-filters. Hausteich owns SQLite and its transactions; RAGite never opens a database or commits.

RAGite 2.0 downloads its model files from a pinned Hugging Face revision while `ragite-models` is built. Run `cargo fetch --locked` and then `./scripts/fetch-ragite-model.sh` (in the Nix reference environment) before building or testing. The script downloads or reuses that revision in `${XDG_CACHE_HOME:-$HOME/.cache}/hausteich/potion-multilingual-128M`, verifies the model, tokenizer and config SHA-256 hashes, and copies the files into the build cache of every Cargo checkout of the pinned RAGite revision (`target/ragite-model-cache/<model revision>`), which `ragite-models` reads unless `RAGITE_MODEL_CACHE_DIR` is set. Model weights are not committed to Hausteich. CI runs the same steps before formatting, linting and tests; after this placement the build and the tests do not use the network.

SQLite runs in WAL mode. Searches and item reads use read-only connections with a consistent read snapshot, so they run concurrently with writes and see only committed state; writes use separate connections serialized by SQLite in immediate transactions, retry `SQLITE_BUSY` with a busy timeout, and report a retryable `503` if the database stays busy. Item fields, chunks and the search document are written in one transaction, so a failed write leaves the previous version intact.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). Security issues: [SECURITY.md](SECURITY.md).

## How this project is built

Hausteich is developed agent-first. AI coding agents write all code,
tests, and documentation, and review each other's changes, under human
direction: specs, design decisions, and acceptance based on observed
behaviour and test results. No human reads the code line by line. This
is a deliberate choice. Quality rests on automated tests, CI, and
independent agent review.

Evaluate the code against your own requirements before you depend on it.
Found a problem? Open an issue.

## License

[PolyForm Noncommercial 1.0.0](LICENSE). Third-party software and its licenses: [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
