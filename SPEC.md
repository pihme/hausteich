# Hausteich specification

Draft for the first cut. Stack and assumptions: [STACK.md](STACK.md). Requirements derived for RAGite: [RAGITE.md](RAGITE.md).

## 1. Goal of the first cut

The owner finds an old mail or document by describing it, faster than in his mail program or file manager.

Three kinds of parts, and one interface between each pair:

```
mailboxes       ──> Rinnsal for IMAP      ─┐
folders         ──> Rinnsal for folders   ─┼─intake──> Hausteich <──query── application
paperless-ngx   ──> Rinnsal for paperless ─┘
```

- **Three Rinnsale** (section 4) each read one kind of source and deliver its items to the pond. They are built in this order: IMAP, folders, paperless-ngx. The first cut is the Rinnsal for IMAP. The later Rinnsale are described in outline so the interfaces leave room for them without fixing their details now.
- **Hausteich** stores what it is handed, cuts it into chunks, embeds and indexes them, and answers queries.
- **Application:** for the first cut an existing MCP client, through a thin MCP adapter that calls the query interface.

## 2. Vocabulary

| Term | Meaning |
| --- | --- |
| Source | One place where data lives, registered in Hausteich under a name: one mailbox, one folder tree, one archive. |
| Item | One thing from a source: a message, a file, a document. Identified by the source and its external id. |
| External id | The id a Rinnsal makes up for an item. Hausteich stores it and never interprets it. It is how a changed item replaces its older state. |
| Locator | A URL or path a Rinnsal stores with an item, to find the original again later. Hausteich stores it and never follows it. |
| Original | The item as it is at the source: the message, the file, the archived document. Hausteich holds only the text it was handed. |
| Chunk | A passage of an item, the unit that is embedded, indexed and returned as a hit. |
| Rinnsal | A helper that draws from one source and fills the pond. |
| Privacy level | A label on a source. Stored and returned; nothing acts on it yet. |

## 3. Intake: Rinnsal to Hausteich

REST over HTTP, JSON bodies, paths under `/v1`.

### 3.1 Sources and tokens

- A source is created on the server by the owner, with a name, a kind (`mail`, `file`, `document`) and a privacy level.
- Each source has one token. A Rinnsal sends it as `Authorization: Bearer …` and can write only to its own source. Tokens live in files on the server.

### 3.2 Deliver an item

`PUT /v1/sources/{source}/items/{id}`

```json
{
  "version": "an opaque string that changes when the item changes",
  "format": "text/plain",
  "text": "the body",
  "title": "the subject, or the file name",
  "author": "who wrote it",
  "recipients": ["…"],
  "date": "2026-03-14T09:26:53Z",
  "container": "the folder or mailbox path",
  "thread": "an id shared by items that belong together",
  "tags": ["labels the source has for the item"],
  "role": "attachment",
  "parent": "the external id of the item this one belongs to: for an attachment, the mail it came with",
  "locator": "a URL or path that lets this Rinnsal find the original again",
  "attachments": [{"name": "offer.pdf", "media_type": "application/pdf", "size": 48211}]
}
```

- `id` is the external id. The Rinnsal makes it up, and it stays the same for the life of the item, so that a later delivery of the same item replaces the earlier one. For mail it has to survive a move between folders.
- `version`, `format` and `text` are required. Everything else is optional, with one exception: an item that is a mail attachment carries `"role": "attachment"` and must carry `parent`. Hausteich refuses an attachment without `parent`, or with a `parent` it does not hold, with `422`. A Rinnsal therefore delivers the message before its attachments.
- `format` is one Hausteich can cut: `text/plain`, `text/markdown`, `text/html`, and `application/vnd.docling.document+json` for documents converted with Docling.
- This one call is the update mechanism. Same `version` as stored: nothing happens, answer `200`. New external id: `201`. Known external id with a new `version`: the stored text, fields and chunks are replaced as a whole, `200`. When and how often a Rinnsal looks for changes is its own business.
- The call returns when the item is searchable. There is no queue in the first cut.
- Knowledge about the source stays in the Rinnsal: it decodes MIME, reads a file, asks the archive, and decides what the text is. Hausteich cuts and indexes what it gets, and never sees a PDF or an office file.
- Attachments are listed, not stored or indexed, in the first cut. Pictures with text are the exception that follows first (4.5).
- No picture data goes into the pond (4.5).

### 3.3 Remove an item

`DELETE /v1/sources/{source}/items/{id}` removes the item and its chunks. Removing an unknown id answers `204` as well. Removing a message removes the attachments that name it as `parent`.

### 3.4 What does the pond have?

`GET /v1/sources/{source}/items?after={id}&limit={n}` lists ids and versions in id order, page by page. A Rinnsal compares this with its source to find what is new, changed or gone, so it needs no state of its own.

### 3.5 Hand out an original

Hausteich never opens a connection, not to a source and not to a Rinnsal. A Rinnsal that can hand out originals stays connected instead and waits to be asked:

- `GET /v1/sources/{source}/fetches` waits until an application asks for an original from this source, and then answers with a fetch id, the external id and the locator the Rinnsal stored. A Rinnsal that holds this call open counts as online.
- `PUT /v1/sources/{source}/fetches/{fetch}` delivers the original, with its media type, or says that it is gone.
- A Rinnsal hands out only items of its own source, and it checks every request against its own limits: the folders it was given, its mailbox, its archive. It does not trust a locator just because Hausteich sent it.
- Handing out originals is optional. A Rinnsal that never calls `fetches` is simply always offline for this purpose.

### 3.6 Writes and searches at the same time

- Hausteich serves searches while Rinnsale write. A search sees only committed state: either the previous version of an item or the new one, never a half-updated item.
- More than one Rinnsal may write at the same time. Hausteich uses SQLite in WAL mode, supports multiple writer connections, and retries when SQLite reports the database is busy. A search does not fail because a write is in progress.

## 4. The Rinnsale

Every Rinnsal runs on a timer or on demand, compares its source with the pond's list (3.4), delivers what is new or changed and removes what is gone. While it runs it can also hand out originals (3.5): the raw message, the file, the archived document. It holds the credentials for its source; Hausteich never does. A Rinnsal may be offline, for example on a laptop that is switched off.

Section 4.1 is the first cut and is detailed. Sections 4.2 to 4.5 are later cuts: they record what the first implementation must leave room for, without fixing every detail.

### 4.1 IMAP

- One source per mailbox. Reads only; it never changes, moves or deletes a message.
- Item id: stable across folder moves. Version: changes when the message's flags or folder change.
- Text: the body, as plain text or HTML. Title: the subject. Author and recipients from the headers, container: the folder, thread: from the reference headers, locator: the message id, tags: the flags.
- Attachments are listed with name, type and size.
- Pictures that come with a message, attached or embedded, go through 4.5. A picture the message only links to is never loaded.
- Every attachment that becomes an item, a picture or anything else, names its message as `parent` (3.2).

### 4.2 Folders on a computer (later cut, outline)

- Runs on each of the owner's computers. One source per folder tree on one computer.
- It reads only the folders the owner lists. It never takes a whole home directory, and it skips hidden files and files that look like keys or credentials.
- Item id: the path below the listed folder. Version: from size and modification time, or a hash. A moved file is a removed item and a new one.
- Text: plain text, Markdown and HTML files as they are. Title: the file name, container: the directory, locator: computer and path.
- PDF and office files go through the extraction service (4.4) and are delivered as Docling documents.
- Picture files go through 4.5.

### 4.3 paperless-ngx (later cut, outline)

- One source for the archive. Reads through the archive's API; it never changes a document.
- Item id: the archive's document id. Version: the document's modification time.
- Text: the text the archive already extracted. Title: the document title, author: the correspondent, date: the document date, tags: the archive's tags, locator: the document's address in the archive.

### 4.4 Extraction service (later cut, outline)

- Not a Rinnsal and not part of Hausteich: a service on the home server that takes a document and returns it as a Docling document. Candidate: docling-serve (STACK.md).
- A Rinnsal that meets a PDF, an office file or a picture sends it there and delivers the result with the format `application/vnd.docling.document+json`. The Rinnsal for folders needs it; the Rinnsal for IMAP needs it for pictures and can use it for other attachments later.
- The service also reads text in pictures (OCR): scanned pages, pictures inside a document, and picture files.
- If the service is not reachable, the Rinnsal skips those files and delivers them on a later run.
- The archive's documents do not need it: paperless-ngx has their text already.

### 4.5 Pictures (later cut, outline)

- **No picture data in the pond.** A Docling document can carry its pictures as embedded data. A Rinnsal removes them before it delivers the document, or asks the service to leave them out. The pond holds text only.
- **Text in a picture inside a document** is read by the extraction service and is part of that document's text. The original of the document, with its pictures, is fetched through the Rinnsal as for any item (3.5).
- **A picture by itself** is a picture file in a folder, or a picture attached to or embedded in a mail. The Rinnsal sends it to the extraction service. If it contains text, it becomes an item of its own: its text is what was read, its `parent` is the mail it came with (required for every mail attachment, 3.2), and its original is the picture, which the Rinnsal hands out like any other original. A picture without text is not delivered.
- **Only what is there.** A Rinnsal uses the pictures a message or file contains. It never loads a picture from an address a mail links to.

## 5. Cutting and indexing

- Hausteich cuts an item into chunks by its format. Chunking belongs to Hausteich; it uses RAGite's built-in cutters where they suffice. A small change to a built-in cutter is made in RAGite; a large change or a new cutter is made in Hausteich. RAGite's built-in chunk length, overlap and heading rules are not binding for Hausteich.
- The title is context for every chunk of the item: a passage of a mail is found together with its subject. How that context is represented is open (section 9).
- Embeddings are computed locally on the CPU. For the first cut the embedding model supports English, German, Spanish and Portuguese.
- Author, recipients, date, container, thread and source are stored per item and usable as filters.
- The search and index core sits behind an internal boundary in Hausteich. RAGite is the first implementation; it can be replaced without changing the intake interface, the query interface or the MCP adapter.
- How this maps onto RAGite, and what RAGite has to change, is in RAGITE.md and STACK.md.

## 6. Query: application to Hausteich

How an AI uses the pond:

1. It asks Hausteich, and gets hits that are already filtered and ranked.
2. It picks what it needs from the hits.
3. For a picked item it fetches the stored text (6.2), or the original through Hausteich and the Rinnsal (6.3). If the Rinnsal is offline, it gets the stored text only.

### 6.1 Search

`POST /v1/search`

```json
{
  "query": "the offer for the heat pump from last spring",
  "filters": {"sources": ["…"], "kinds": ["mail"], "author": "…", "after": "2026-01-01", "before": "2026-07-01", "container": "…"},
  "limit": 10
}
```

Answer: a list of hits, best first. Each hit has the chunk text, a score, and the item it belongs to: source, id, title, author, date, container, thread, parent, locator and privacy level. Several chunks of one item are returned as one hit with its best passages.

- A search needs no language model.
- An application has its own token, for reading only.

### 6.2 Fetch an item

`GET /v1/sources/{source}/items/{id}` returns the stored text and all fields of one item.

### 6.3 Fetch the original

`GET /v1/sources/{source}/items/{id}/original`

- If the source's Rinnsal is online, Hausteich passes the request on (3.5), waits a limited time, and returns the original with its media type.
- If the Rinnsal is offline, does not answer in time, or reports the original gone, the answer says so and carries no content. The application then uses the stored text (6.2).
- Hausteich does not keep originals. Every fetch goes to the Rinnsal again.

### 6.4 MCP adapter

A small separate process offers three tools and adds nothing of its own:

- `search` calls 6.1.
- `get_item` calls 6.2 and returns the stored text.
- `get_original` calls 6.3. When the original is not available it returns the stored text and says that it is not the original.

## 7. Rules

- Hausteich never opens a connection: not to a source and not to a Rinnsal. Rinnsale and applications come to it.
- A Rinnsal reads its source and never changes it. It hands out only what belongs to its own source.
- Nothing in Hausteich or the MCP adapter sends data anywhere. An AI that uses the pond can read and has no tool that sends.
- Embeddings are computed on the server.
- Searches see committed data only and do not fail because a write is in progress (3.6).
- The search and index core can be replaced without changing the HTTP interfaces (section 5).

## 8. Done when

The first cut is reached with the Rinnsal for IMAP alone, with message bodies; the other two follow on the same interface without changing it. For the first cut:

- Everything from the mailbox is in the pond, and a second run delivers only what changed.
- An item deleted or moved in the mailbox is gone or moved in the pond after the next run.
- The owner finds five items he names in advance by describing them, each within the first ten hits.
- A changed item shows its new text in a search after the next run, and its old text no longer.
- Text in English, German, Spanish and Portuguese is searchable.
- With the Rinnsal running, the original of a hit can be fetched; with the Rinnsal stopped, the same request says so and the stored text is still there.
- Searches keep working while one or more Rinnsale write, and never show a half-updated item.

For each later Rinnsal, the same points apply in the order of section 4. Once the extraction service is in place:

- A PDF or office file in a listed folder is found by its content, and no picture data is in the pond.
- A picture with text on it, in a folder or in a mail, is found by words that are on it, and the picture comes back as the original.

## 9. Open questions

Decisions deferred from the first refinement pass:

- Title context: how a chunk carries its item's title (for example as an outer heading path), what happens when an item has no title, and how it combines with a Docling document's own heading path.
- Filters: which of `sources`, `kinds`, `author`, `after`, `before` and `container` must narrow before ranking, and their matching rules (equality, ranges, date format, time zone).
- Results: how many passages of one item are returned as one hit, how they are ordered, how the item score is formed, and whether items are grouped by thread.
- Docling: which docling-serve release and Docling schema version are pinned, whether RAGite rejects, accepts or warns on an unsupported version, and which side removes pictures.
- Chunking split: which RAGite built-in cutters Hausteich reuses and which it implements itself.
- Model: which multilingual model is chosen, and how the vector distance cutoff is set for it.

Existing open questions:

- Transport inside the home network: plain HTTP with tokens, or TLS.
- Whether the Rinnsal for IMAP sends HTML bodies as HTML or as extracted text, and what it does with quoted replies and signatures.
- Whether the extraction service is docling-serve as it comes, and how long it takes per document on the home server.
- Mail attachments other than pictures: when they are sent through the extraction service and become items of their own.
- Pictures: how much recognised text makes a picture one "with text", the smallest picture worth sending (logos, icons and tracking pixels should be skipped), and which languages the text recognition is set up for.
- How long text recognition takes on the home server when a mailbox holds many pictures.
- How long Hausteich waits for a Rinnsal before it reports an original as not available, and the largest original it passes on.
- What the MCP adapter does with an original that is not text, such as a PDF.
- How the Rinnsal for folders recognises files it must not deliver, beyond hidden files.
