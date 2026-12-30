# Hausteich specification

Specification of Hausteich and its Rinnsale. Stack and assumptions: [STACK.md](STACK.md). Requirements derived for RAGite: [RAGITE.md](RAGITE.md).

## 1. Goal of the first cut

The owner finds an old mail or document by describing it, faster than in his mail program or file manager.

Three kinds of parts, and one interface between each pair:

```
mailboxes       ──> Rinnsal for IMAP      ─┐
folders         ──> Rinnsal for folders   ─┼─intake──> Hausteich <──query── application
paperless-ngx   ──> Rinnsal for paperless ─┘
```

- **Three Rinnsale** (section 4) each read one kind of source and deliver its items to the pond. They are built in this order: IMAP, folders, paperless-ngx. The first cut is the Rinnsal for IMAP. The folder and paperless-ngx Rinnsale are built. They use the same intake, and they add `content_hash` and the copies read (6.5).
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
| Content hash | The lowercase hex SHA-256 of an item's original bytes. Items that share it are the same bytes. Hausteich stores it and matches it for the copies read. |
| Chunk | A passage of an item, the unit that is embedded, indexed and returned as a hit. |
| Rinnsal | A long-running helper process that draws from one or more sources and fills the pond. |
| Privacy level | A label on an item, either `default` or `sensitive`; the default is `default`. Stored and returned; nothing acts on it yet. |
| Title context | The item's title carried as the outermost heading-path entry of every chunk. |
| Custom fields | Fields specific to a Rinnsal kind, sent in the item's `fields` object. Hausteich stores and returns them; it does not interpret them. |
| Attachment | One listed part of an item: a name, a media type, a size and the external id an attachment item would have. |
| Attachment item | An item delivered for an attachment. It carries `role: attachment` and a parent. |
| Forwarded message | An attachment item whose original is a nested mail (`message/rfc822` or `message/global`). |
| Archive file | A zip or tar opened one level. In mail it is an attachment item. In a folder it is the file. The word archive alone remains the paperless-ngx source. |

## 3. Intake: Rinnsal to Hausteich

REST over HTTPS (TLS), JSON bodies, paths under `/v1`.

### 3.1 Rinnsale, sources and tokens

- A Rinnsal is a long-running process. On first start it registers with Hausteich, proposing its own name and one or more sources. Each source has a proposed name and a kind (`mail`, `file`, `document`). One Rinnsal process may register several sources; for example, the IMAP Rinnsal may propose several mailboxes as several sources.
- `POST /v1/registrations` takes the proposed Rinnsal name and sources. Hausteich stores the registration as pending and returns a registration id and a secret.
- The Rinnsal polls `GET /v1/registrations/{registration}` with `Authorization: Bearer <secret>`. The answer is `pending`, `approved` or `denied`.
- The owner uses the admin UI (section 7) to review a pending registration, edit the proposed source names, and approve or deny the Rinnsal.
- On approval, Hausteich creates the sources and returns them, each with its own token, in the registration answer. A Rinnsal sends a source's token as `Authorization: Bearer …` and can write only to that source. The Rinnsal stores its tokens locally.
- If the owner denies the registration, the Rinnsal stops trying and exits. If the owner revokes a Rinnsal, all sources and items it registered are deleted and its tokens stop working; the Rinnsal may register again. The owner may also revoke a single source of a multi-source Rinnsal; that deletes only that source's items, chunks and token, while the Rinnsal keeps its other sources.
- All HTTP traffic, including registration, intake, query, original fetches and the admin UI, uses TLS. Hausteich generates a self-signed certificate on first start. The admin browser accepts it once with a warning. Each Rinnsal is configured with the server URL and the certificate's SHA-256 fingerprint and pins it; no CA is installed on devices.
- `GET /v1/tls-fingerprint` returns the SHA-256 fingerprint of the server certificate as JSON, `{"sha256": "…"}`, with the fingerprint in lowercase hex. The read needs no token. The admin UI shows the same fingerprint, in lowercase hex and in colon-separated hex, so the owner can configure the Rinnsale and the MCP adapter with it.

### 3.2 Deliver an item

`PUT /v1/sources/{source}/items/{id}`

Every Rinnsal sends the same common fields. Fields specific to one Rinnsal kind go in `fields`.

```json
{
  "version": "an opaque string that changes when the item changes",
  "format": "text/plain",
  "text": "the body",
  "title": "the subject, or the file name",
  "author": "who wrote it",
  "date": "2026-03-14T09:26:53Z",
  "container": "the folder or mailbox path",
  "tags": ["labels the source has for the item"],
  "privacy": "a label for this item",
  "role": "attachment",
  "parent": "the external id of the item this one belongs to: the message, forwarded message or archive file",
  "locator": "a URL or path that lets this Rinnsal find the original again",
  "content_hash": "lowercase hex SHA-256 of the original bytes",
  "fields": {
    "recipients": ["…"],
    "thread": "an id shared by items that belong together",
    "attachments": [{"name": "offer.pdf", "media_type": "application/pdf", "size": 48211, "id": "the attachment item's external id"}]
  }
}
```

- `id` is the external id. The Rinnsal makes it up, and it stays the same for the life of the item, so that a later delivery of the same item replaces the earlier one. For mail it has to survive a move between folders.
- `version`, `format` and `text` are required. Everything else is optional, with one exception: an attachment item carries `"role": "attachment"` and must carry `parent`. Hausteich refuses an attachment item without `parent`, or with a `parent` it does not hold, with `422`. A Rinnsal therefore delivers a message before its attachment items, and a forwarded message or archive file before its own children.
- `parent` is stored on the child item. The children of an item are the items whose `parent` is its external id; no separate `children` field is sent or stored.
- `fields` is an object of custom fields for the Rinnsal kind. Its keys and values are defined by that Rinnsal; Hausteich stores and returns them and does not interpret them. For the IMAP Rinnsal, `fields` holds `recipients`, `thread`, `attachments` and `flags`.
- `content_hash` is the lowercase hex SHA-256 of the original bytes. Every Rinnsal sets it when it delivers an item. Hausteich stores it and matches it for the copies read (6.5). It does not interpret the other custom fields. A patch that sets `content_hash` leaves the text and the chunks as they are. A PUT with the same version refreshes only the five mutable things and leaves a stored `content_hash` as stored, so an item that already exists receives a missing hash by patch.
- `format` is one Hausteich can cut: `text/plain`, `text/markdown`, `text/html`, and `application/vnd.docling.document+json` for documents converted with Docling.
- `PUT /v1/sources/{source}/items/{id}` replaces the whole item. Same `version` as stored: the item's `author`, `container`, `tags`, `locator` and custom fields take the request's values and the item is updated in place, answer `200`; its `text`, `format`, `title`, `date`, `privacy`, `role`, `parent` and a stored `content_hash` stay as stored, and a request that changes none of those five writes nothing. New external id: `201`. Known external id with a new `version`: the stored text, all item fields (common and custom) and chunks are replaced as a whole, `200`. When and how often a Rinnsal looks for changes is its own business.
- `PATCH /v1/sources/{source}/items/{id}` updates one stored item. The caller is the source token. The body is any subset of the attributes above. An omitted attribute stays as stored. A present attribute replaces that value. `fields` merges one level, so `{"fields": {"flags": ["\\Seen"]}}` replaces the flag list and leaves the other custom fields. The call does not create an item. An unknown item answers `404`. A body that is not a JSON object answers `422` and changes nothing. Sending `text`, `format` or `title` rebuilds the chunks. Any other attribute, including `version`, `content_hash` and `fields`, leaves the text and the chunks as they are. Hausteich stores a custom field as it is given and does not interpret it.
- A delivery or a patch returns when the item is searchable. There is no queue in the first cut.
- `privacy` is a label on the item, set by the Rinnsal. Its values are `default` and `sensitive`; the default is `default`. Hausteich stores it and returns it with the item and in search hits. It does not interpret it.
- Knowledge about the source stays in the Rinnsal: it decodes MIME, reads a file, asks the archive, and decides what the text is. Hausteich cuts and indexes what it gets, and never sees a PDF or an office file.
- The IMAP Rinnsal lists all attachments in its custom `fields.attachments`. A supported attachment is also delivered as a child item when it passes the relevance rules in 4.1; skipped and unsupported attachments stay in the manifest only.
- No picture data goes into the pond (4.5).

### 3.3 Remove an item

`DELETE /v1/sources/{source}/items/{id}` removes the item and its chunks. Removing an unknown id answers `204` as well. Removing an item removes every descendant: the items that name it as `parent`, and the items that name those as `parent`, to any depth.

### 3.4 What does the pond have?

`GET /v1/sources/{source}/items?after={id}&limit={n}` lists one source's items in id order, page by page. Each entry carries the stored attributes except `text` and `format`: `id`, `version`, `title`, `author`, `date`, `container`, `tags`, `privacy`, `role`, `parent`, `locator`, `content_hash` and `fields`. Chunks are not included. A Rinnsal compares this list with each of its sources to find what is new, changed or gone, so it needs no state of its own. Reading one item still returns the stored text and the format.

### 3.5 Hand out an original

Hausteich never opens a connection, not to a source and not to a Rinnsal. A Rinnsal is a long-running process and stays connected while it runs, waiting to be asked:

- `GET /v1/sources/{source}/fetches` waits until an application asks for an original from this source, and then answers with a fetch id, the external id and the locator the Rinnsal stored. A Rinnsal holds this call open for each of its sources. While the call is open, that source is online; when it ends, the source is offline. The admin UI shows this status.
- `PUT /v1/sources/{source}/fetches/{fetch}` delivers the original, with its media type, or says that it is gone.
- A Rinnsal hands out only items of its own sources, and it checks every request against its own limits: the folders it was given, its mailbox, its archive. It does not trust a locator just because Hausteich sent it.
- A Rinnsal is expected to be online while its process runs. If the process stops, its computer is off or it cannot reach Hausteich, it is offline: the dashboard shows that, and fetches for its sources report the original unavailable while the stored text remains searchable.
- Each source keeps one long-poll open while an original is delivered. A task that arrives on that poll is queued, and the next long-poll is opened at once. A second idle poll is not registered, because the newest waiter would take the task. A fetch that finds no waiter answers `503` with `Retry-After` and an empty body. A busy database answers `503` with a JSON body. The two answers stay distinct. The same loop is in every Rinnsal.

### 3.6 Writes and searches at the same time

- Hausteich serves searches while Rinnsale write. A search sees only committed state: either the previous version of an item or the new one, never a half-updated item.
- More than one Rinnsal may deliver items at the same time. Hausteich uses SQLite in WAL mode, so searches run concurrently with a write transaction. SQLite serializes write transactions; multiple writer connections may attempt writes, and Hausteich retries when SQLite reports the database is busy. A search does not fail because a write is in progress.

## 4. The Rinnsale

Every Rinnsal is a long-running process. It compares each of its sources with the pond's list (3.4), delivers what is new or changed and removes what is gone, and stays connected to hand out originals (3.5): the raw message, the file, the archived document. It holds the credentials for its sources; Hausteich never does. A Rinnsal is expected to be online while its process runs. It is offline when its process stops, its computer is off or it cannot reach Hausteich, for example on a laptop that is switched off; then only the stored text is available.

Sections 4.1 to 4.5 are built and detailed: the IMAP Rinnsal (4.1), the folder Rinnsal (4.2), the paperless-ngx Rinnsal (4.3), the Docling conversion process (4.4) and pictures (4.5). The Docling client, the page counter, the archive opener, the fetch long-poll, content hashing and the comparison with the pond list are one shared library. Each Rinnsal calls it and keeps only the walk of its own sources.

Each Rinnsal keeps its approved sources and their tokens in its state file. A missing state file means no stored state. The state file is written by writing a temporary file beside it and renaming it into place, so an interrupted write leaves the previous file. On Unix the file is owner-only (`0600`), and a directory the write creates for it is owner-only (`0700`). A directory that already exists keeps its permissions.

### 4.1 IMAP

- One source per mailbox. A single IMAP Rinnsal process may register several mailboxes as several sources. Reads only; it never changes, moves or deletes a message.
- Item id: stable across folder moves. Version: changes when the folder changes. IMAP flags do not change it.
- Text: the HTML part as `text/html` when present, otherwise the plain-text part as `text/plain`; quoted replies and signatures are kept unchanged. Title: the subject. Author: from the headers, date: from the headers, container: the folder, locator: the message id. Custom fields: `recipients` from the headers, `thread` from the reference headers, `attachments`, and `flags` (the IMAP flags). Tags are not the flags.
- Attachment items are delivered. A text part becomes an item as it is; a forwarded message and an archive file become items with their own children; a PDF or office file becomes a Docling document when the conversion process (4.4) answers, and a part it does not convert stays in the list; a picture waits for the OCR process (4.5).
- The parts `mail-parser` lists as attachments are the attachment set. The part chosen as the message body is not one of them. A picture the message only links to is never loaded. The walk stops where the parser stops: nesting depth 64, 10,000 parts, or 3 transfer-encoded nested messages. A part the parser did not open is one list entry and is not walked.
- Each attachment is listed with `name`, `media_type`, `size` and `id`. The name is the filename, otherwise the Content-Id, otherwise `attachment-N`. A second sibling with the same name gets `-2`, then `-3`, in MIME order. The `id` is written when the parent item is delivered. The list does not record whether the attachment item was delivered; a missing item means the attachment stayed in the list only. The parent item is not written again after conversion.
- The external id of an attachment item is its parent's external id, then `~`, then the lowercase hex SHA-256 of the disambiguated name. A mailbox message id is `msg-` or `raw-` plus hex, so the `~` marks an attachment id. The same id on a later delivery replaces the item. The locator is how this Rinnsal finds that part again; Hausteich stores it and does not follow it.
- An attachment item carries `role: attachment` and its parent's external id. A file or picture attachment item has no `fields`. Its title is the manifest name. Its author, date, container, tags and privacy are copied from the message the part belongs to. For a part taken from a forwarded message, author and date come from that forwarded message when it has them, and otherwise from the mailbox message; container, tags and privacy come from the mailbox message. The forwarded subject is not copied onto a file or picture.
- The version of an attachment item is the SHA-256 of its decoded bytes, and its `content_hash` is that same value. The message's `content_hash` is the SHA-256 of the raw message. When the stored item has no `content_hash`, the Rinnsal patches it the next time the body is read. A flag change does not read the body. The same version stays in place, and Docling and OCR are not called again for it. Changed bytes are delivered again under the same id. A part that has no item yet is tried again the next time the message body is read, including a child of a forwarded message or archive file whose own bytes are unchanged. The message version above changes with the folder, so that read happens when the message is new to the pond or its folder has changed. A flag change patches `fields.flags` and does not fetch the body. The Rinnsal compares the mailbox flags with `fields.flags` on the pond list and sends the patch only when they differ, ignoring order. A later sync that sees the same folder and the same flags does not fetch the body. A restart uses that same comparison.
- The pond list used for reconcile carries every stored attribute except `text` and `format` (3.4). The Rinnsal recomputes the attachment ids from the mailbox. Message items are reconciled against the mailbox; attachment items are reconciled against the attachments of their parent. An attachment that disappeared is deleted. A different version is a full delivery, so a folder change still fetches the body. A folder change that leaves the part bytes the same updates the message and leaves its attachment items in place. A flag change patches `fields.flags` and leaves the message and its attachment items in place. Removing a message removes its descendants (3.3).
- The original of an attachment item is that part's decoded bytes and that part's media type. The original of the message is the raw message, `message/rfc822`. The fetch rules in 3.5 apply, including the 50 MB pass-through. A part larger than 50 MB stays in the list and is not sent to Docling or OCR.
- With the Docling conversion process and the OCR process (4.4, 4.5), a listed part becomes an attachment item as follows. The 15-word rule is the only relevance rule; a more sophisticated classifier is future work. There is no deduplication across messages.
  - `text/plain`, `text/markdown` and `text/html` keep that type. Any other `text/*` part is delivered as `text/plain` with the decoded text. A text part with no characters stays in the list.
  - `application/pdf` and an office document type (Word, Excel, PowerPoint, OpenDocument, RTF) are sent to Docling. The item is delivered only when Docling returns a document, as `application/vnd.docling.document+json`. A part Docling does not turn into a document stays in the list. The Rinnsal does not keep a further allow-list of office versions.
  - A picture, attached or embedded (`image/*`), is delivered only when OCR recognises at least 15 words. Its text is that reading, as `text/plain`.
  - A forwarded message becomes an item as below.
  - An archive file becomes an item as below.
  - Every other part stays in the list. It is not sent to Docling.
- These items belong to the mail source. A search filtered with kind `mail` returns them together with messages. Role and parent are already on each hit. This outline adds no role filter.

**Forwarded messages.** A `message/rfc822` or `message/global` part is delivered as an attachment item even when its body is empty, so its attachments have a parent. Its parent is the message item that carried it: the mailbox message, or the forwarded message one level out. Its text is chosen like a mailbox message, HTML when present and otherwise plain text, and the text is empty when the nested message has no body. Its title is the forwarded subject, or the wrapper's list name when there is no subject. Author and date come from its own headers. It carries `recipients`, `thread` and `attachments`, taken from the nested message by the same rules as a mailbox message. Its original is the nested-message part. Its attachments are its children and follow the rules above. A wrapper the parser did not open is not delivered, and the parts inside it are not items.

**Archive files.** An archive file is a zip, a tar, or a tar compressed with gzip, bzip2 or xz, recognized by a case-insensitive filename suffix: `.zip`, `.tar`, `.tgz`, `.tar.gz`, `.tar.bz2`, `.tbz2`, `.tar.xz`, `.txz`. A lone `.gz` is not an archive file. 7z and rar are not opened in this outline. The case this covers: a tarball or zip of logs attached to a mail, including a mail the owner sent to himself, can be fetched as itself, and the files inside it can be found by their content.

- The archive file is an attachment item. Its parent is the message it was attached to. Its original is the file bytes and the part's media type. Its text is `text/plain`, one member path per line, in archive order. It carries `fields.attachments` for those members and no other custom fields. Author, date, container, tags and privacy are copied the same way as for any other attachment of that message. A delivered member copies that same context, and its parent is the archive file.
- Only one level is opened. A `.tar.gz` is one archive file. A member that is itself an archive file is listed and is not opened and not delivered. A mail file inside an archive file is not walked.
- A member's name is its path inside the archive file. A `\` is stored as `/`, and a leading `/` is dropped. The path is a name: directory entries are omitted, links are omitted and not followed, and the name is never used as a filesystem path. Two members with the same path take `-2`, `-3` in archive order.
- The filename extension, compared case-insensitively, types the member. `.txt`, `.log`, `.csv`, `.json` and `.xml` are `text/plain`. `.md` is `text/markdown`. `.html` and `.htm` are `text/html`. A name with no extension is `text/plain` when the bytes contain no NUL byte, and stays listed otherwise. Text members are decoded as UTF-8, with the Unicode replacement character where the bytes are not UTF-8. A text member with no characters stays listed. `.pdf`, `.doc`, `.docx`, `.xls`, `.xlsx`, `.ppt`, `.pptx`, `.odt`, `.ods`, `.odp` and `.rtf` go to Docling. `.png`, `.jpg`, `.jpeg`, `.gif`, `.tif`, `.tiff`, `.webp` and `.bmp` go through the 15-word rule. Every other member stays listed.
- Opening stops after 1000 file members, or when the next member would make the summed size exceed 200 MB. The declared size is not trusted. A member declared above the member limit is listed and its bytes are not read. A member inside the limit is read only up to one byte past the limit. When the bytes read exceed the limit, the member is listed and not delivered. The sum counts the greater of the declared size and the bytes actually read, so a lying header cannot pass the 200 MB cap. The member that would cross either cap, and every member after it, is left out of the listing. Zip and tar follow this rule, including a tar size that disagrees with its header. For mail the member limit is 50 MB, and an archive file above 50 MB stays listed and is not opened. An archive file that cannot be read, including an encrypted one, is still delivered, with an empty listing, so the file itself can be fetched. Page counting (4.4) uses this same bounded read.

### 4.2 Folders on a computer

- One process runs on each computer. The config names the computer. Each listed root is one source of kind `file`. The root has a name and a path. The proposed source name is the computer name, a space, and the root name. A root may be the home directory. A root whose path is `/`, or a parent of the home directory, is refused. A root that is a symlink is followed, unless its target is `/` or a parent of the home directory, which is refused.
- The example config holds the roots, the directory blacklist, the skip-name list, `max_file_bytes` of 25000000 and `sync_interval_secs` of 300, and the same Hausteich and Docling settings as the IMAP Rinnsal. The example blacklist lists `GitHub`. The example skip-names are `id_rsa`, `id_dsa`, `id_ecdsa`, `id_ed25519`, `credentials.json`, `secrets.json`, and the suffixes `.pem`, `.key`, `.p12`, `.pfx`, `.kdbx` and `.env`. The code contains none of those names or that size. A missing config file, or a missing one of these keys, keeps the process from starting.
- A qualifying file is one item. A directory is a container. The external id is the path below the root, with `/` between components, carried as one percent-encoded path segment. The title is the file name. The container is the directory below the root, and it is empty when the file sits directly in the root. The date is the modification time. Author and tags are empty. Privacy stays `default`. The locator is the computer name, `://`, and the walked path, as in `laptop://docs/report.pdf`. The resolved path is not stored.
- The version is the SHA-256 of the file bytes, and `content_hash` is that same value. `fields` holds `size` and `modified`. A later sync reads the file only when the size or the modification time differs from those stored values, or when the pond has no item for that id. The same bytes keep the same version, so Docling is not called again. A renamed or moved file is a new id, and the old id is removed. Size and modification time come from the file, or from the symlink target when the walk followed a link.
- Plain text, Markdown and HTML use the member types in 4.1, including a file with no extension whose bytes contain no NUL. Text is decoded as UTF-8, with the Unicode replacement character where the bytes are not UTF-8. A PDF or office file goes through Docling (4.4) and is that file's item. An image file, recognized by the picture suffixes in 4.1, is not an item and is not sent to Docling or OCR. Any other file is not delivered. A file with no bytes is not delivered. A file larger than `max_file_bytes` is not delivered.
- A path is skipped when any component's name starts with `.`, including everything under it. A blacklist entry matches a directory component, case-sensitively, and that directory is skipped. A skip-name matches a file name without regard to case: an exact name, or a name that ends with one of the suffixes. Devices, sockets and fifos are skipped. Symlinks are followed, including a symlink that leaves the root, and the target is checked with these same rules. The id is the path the walk saw. A cycle is walked once. A symlink whose target is `/`, or a parent of the home directory, is skipped.
- An archive file uses the suffixes and the member rules in 4.1: one level, names, nesting and links. It is an item even when it is larger than `max_file_bytes`. Hausteich still refuses to pass through an original above 50 MB (6.3). Its text is the member paths, one per line, and it carries `fields.attachments`. A member is classified as a loose file in this section, not by the mail 15-word rule. A delivered member's id is the archive path, `/`, and the member path. Its parent is the archive, its role is `attachment`, its title is the member path, and its author, date, container, tags and privacy are copied from the archive item. An image member, a member larger than `max_file_bytes`, and any other member that does not qualify stays in the listing. Opening uses the shared archive rule above, with this file's member limit in place of the mail limit of 50 MB, and stops after 1000 file members or a summed 200 MB. An archive that cannot be read is delivered with an empty listing.
- A file that cannot be read, and a PDF or office file that Docling does not convert, leaves no item and is tried again on the next sync.
- On each sync the Rinnsal deletes every item the current rules would not deliver. That includes a new blacklist entry, a new skip-name, a lower size limit, a root removed from the config, and a file that is gone. Deleting an archive item removes its members (3.3). A removed root leaves its source registered until the owner revokes it. The Rinnsal still deletes that source's items with the token it holds. When an exclusion is taken out, a later sync delivers the file again.
- To hand out an original, the Rinnsal walks the id from the root and applies the current rules. It does not open the locator as a filesystem path. When the walk is excluded, the target is gone, or the file no longer qualifies, the original is gone.

### 4.3 paperless-ngx

- Its own long-running process beside the archive. It registers one source of kind `document`. The proposed name comes from the config; the example uses `paperless`. It authenticates to the archive with a token and only reads. It is not a plugin inside paperless-ngx. The config holds the archive base URL, the token, and the same Hausteich connection, state file and sync interval as the IMAP Rinnsal. The example uses `sync_interval_secs` of 300. It uses the shared long-poll, content hash and pond comparison. It does not open archive files.
- One item per archive document id, using the latest file version. The Rinnsal reads the documents the token can see and skips the trash. A document that leaves that list is deleted from the pond. A document restored from the trash is delivered again on the next sync.
- The text is the archive's extracted `content`, as `text/plain`. Empty content is still delivered. The title is the document title. The author is the correspondent's name, and it is empty when the document has none. The date is `created`. The tags are the tag names. The container is the storage path's name, and it is empty when the document has none. The version is `modified`. The locator is `{archive base URL}/documents/{id}/`. The original is the uploaded file (`original=true`), loaded by the document id. `fields.document_type` is the document type's name. The archive's own custom fields stay in the archive.
- `content_hash` is `original_checksum` from `GET /api/documents/{id}/metadata/` when that value is 64 hex characters. Otherwise the Rinnsal downloads the uploaded file and computes the SHA-256. It does not write a hash back into the archive. These documents are not sent to Docling (4.4).
- A correspondent, tag, storage path or document type can be renamed or deleted without the document's `modified` changing. A later sync compares the stored author, tags, container and document type with the names the archive lists now and delivers the document again when they differ, even though `modified` did not change.
- When `paperless.url` changes, the stored locators name the old URL. A later sync compares each stored locator with the locator for the configured URL and delivers the document again when they differ, so the stored locators name the configured URL.
- A correspondent, tag, storage path or document type that the archive answers `404` for has no name: the author or the container is empty, that tag is left out, or `fields.document_type` is absent. The document is still delivered, and the sync does not fail.

### 4.4 Docling conversion process

- **Docling conversion is a separate process**, not part of a Rinnsal or Hausteich: it runs on the home server, takes a document and returns a Docling document. It is pinned to docling-serve v1.43.0, the CPU image. The search core accepts any `DoclingDocument`, records its schema version, and warns on an unknown version.
- The Rinnsal submits one file to `POST /v1/convert/file/async` and polls until the task finishes. Documents and pictures share one queue in that process, so one file is in flight at a time. Another Rinnsal process may have its own call in flight. The home server sets `DOCLING_SERVE_API_KEY`. The Rinnsal sends it as `X-Api-Key`, keeps it with its source credentials, and never logs it. Hausteich never sees it. Remote services stay disabled, and callbacks stay disabled. A folder image file is not sent here (4.2).
- A PDF or office file is requested with `to_formats=json`, `image_export_mode=placeholder`, `include_images=false`, `do_ocr=true`, `force_ocr=false`, `ocr_preset=easyocr`, `ocr_lang` of `en`, `de`, `es` and `pt`, `pipeline=standard`, `do_pdf_heading_hierarchy=true` and `table_mode=accurate`. Picture description, picture classification, chart extraction, formula enrichment and Docling's own chunker stay off. The PDF backend stays the server default. Text files are delivered as they are and are not sent here. A picture on its own uses 4.5.
- The delivered text is `document.json_content` when `status` is `success`, with format `application/vnd.docling.document+json`. Any other status is a failure. The Rinnsal still removes picture data before delivery (4.5).
- The Rinnsal sets `document_timeout` for that call and stops waiting at the same moment. The budget is 30 seconds per page, at least 1 minute, and at most 20 minutes. Thirty seconds per page stands in for a fully scanned page on four CPU cores with accurate tables. It comes from the Docling paper's 13 seconds of EasyOCR per such page on 8 vCPUs (arXiv:2501.17887), not from a measurement of this image.
  - A PDF contributes the `/Count` of its page tree, read without rendering the pages. When that count cannot be read, the budget is the 20-minute ceiling. The Rinnsal does not look inside pages for embedded images.
  - An image contributes one page.
  - PowerPoint and ODP contribute one page per slide, counted from the slides in the file.
  - Word, ODT and RTF contribute the page count stored in the file. When that count is missing or zero, the budget is the 20-minute ceiling.
  - A spreadsheet contributes one page per 500 used rows, and at least one page for each non-empty sheet. When the used range cannot be read, the budget is the 20-minute ceiling.
- A call that does not finish within its budget, a process that is not reachable, or a process that returns an error, leaves the part in the list. For mail it is tried again the next time the message body is read and the part has no item yet (4.1). For a folder file it is tried again on the next sync while the pond has no item (4.2).
- The archive's documents do not need it: paperless-ngx has their text already.

### 4.5 Pictures

- **No picture data in the pond.** A Docling document can carry its pictures as embedded data. A Rinnsal removes them before it delivers the document. The Docling conversion process may also drop pictures it finds in a PDF. The pond holds text only.
- **OCR is a separate process**, not part of a Rinnsal or Hausteich. A Rinnsal sends pictures to it and receives the recognised text. The Docling conversion process uses it for scanned pages and pictures inside documents. The first implementation uses the same docling-serve call as 4.4, with `to_formats=text` and the same OCR settings (`ocr_preset=easyocr`, `ocr_lang` of `en`, `de`, `es` and `pt`). The 15-word count is on `text_content`. That Docling document is not stored. The budget for one picture is the one-page budget.
- **Text in a picture inside a document** is read by OCR and is part of that document's text. The original of the document, with its pictures, is fetched through the Rinnsal as for any item (3.5).
- **A picture by itself** is a picture attached to or embedded in a mail, a forwarded message or a mail archive file. The Rinnsal sends it to the OCR process. If OCR recognises at least 15 words of text, it becomes an item of its own: its text is what was read, its `parent` is the item it belongs to (required for every mail attachment, 3.2), and its original is the picture, which the Rinnsal hands out like any other original. A picture below that threshold is not delivered. An OCR error leaves the picture in the list, as a Docling error does (4.4). A folder image file is not sent (4.2). An image member of a folder archive stays in that archive's listing and is not delivered.
- **Only what is there.** A Rinnsal uses the pictures a message or file contains. It never loads a picture from an address a mail links to.

## 5. Cutting and indexing

- Hausteich cuts an item into chunks by its format. Chunking belongs to Hausteich; it uses RAGite's built-in cutters where they suffice. A small change to a built-in cutter is made in RAGite; a large change or a new cutter is made in Hausteich. RAGite's built-in chunk length, overlap and heading rules are not binding for Hausteich.
- The title is context for every chunk of the item: it is the outermost heading-path entry of every chunk, embedded and full-text indexed together with the chunk, but not part of the returned chunk text. An item without a title adds no entry. For a Docling document, the item title sits above the document's own heading path.
- Embeddings are computed locally on the CPU by the built-in RAGite model. The first cut enables the `ragite-models` feature `potion-multilingual-128M`, which supports English, German, Spanish and Portuguese. The table's model descriptor stores its id, dimension and maximum cosine distance. The built-in model default cutoff is 1.0; Hausteich's calibrated cutoff for `potion-multilingual-128M` is 0.75 (synthetic acceptance paraphrases <= ~0.50 cosine distance, unrelated tokens ~0.95), stored in the table descriptor.
- Source, author, date and container are usable as filters. Custom fields are stored and returned with the item.
- The search and index core sits behind an internal boundary in Hausteich. RAGite is the first implementation; it can be replaced without changing the intake interface, the query interface or the MCP adapter.
- Hausteich bundles SQLite and owns the connection and transaction; RAGite uses that context and never opens or commits.
- How this maps onto RAGite, and what RAGite has to change, is in RAGITE.md and STACK.md.

## 6. Query: application to Hausteich

How an AI uses the pond:

1. It asks Hausteich, and gets hits that are already filtered and ranked.
2. It picks what it needs from the hits.
3. For a picked item it fetches the stored text (6.2), or the original through Hausteich and the Rinnsal (6.3). If the original is unavailable, Hausteich answers with a retryable status and the application may retry later; stored text is fetched separately (6.2).
4. For an item it already has, it can ask which other items carry the same original bytes (6.5).

### 6.1 Search

`POST /v1/search`

```json
{
  "query": "the offer for the heat pump from last spring",
  "filters": {"sources": ["…"], "kinds": ["mail"], "author": "…", "after": "2026-01-01", "before": "2026-07-01", "container": "…"},
  "limit": 10
}
```

Answer: a list of hits, best first. A search returns one hit per item, with up to three best passages ordered by score; the item score is its best chunk score. Thread grouping is not done in the first cut. Each hit has the chunk text, a score, and the item it belongs to with all its metadata fields, common and custom: source, id, version, format, title, author, date, container, tags, privacy, role, parent, locator, content hash and custom fields.

- All six filters narrow candidates before ranking. `sources`, `kinds`, `author` and `container` use equality or `IN`; `after` is inclusive and `before` exclusive, both ISO-8601 UTC dates. `kinds` is the source kind, so `mail` includes a mailbox's messages, forwarded messages, archive files and other attachment items.
- Hausteich uses RAGite's grouped document-level search surface for the one-hit-per-item answer.
- A search needs no language model.
- In the first cut an application needs no token for reading: search, get item, get original, the item list and the copies read are open on the home network. A read that carries a bearer token must carry the token of the source it reads: Hausteich answers `401` for a token it does not know and `403` for another source's token. Writes require source tokens.

### 6.2 Fetch an item

`GET /v1/sources/{source}/items/{id}` returns the stored text and all fields of one item.

### 6.3 Fetch the original

`GET /v1/sources/{source}/items/{id}/original`

- If the source's Rinnsal is online, Hausteich passes the request on (3.5), waits 10 seconds, and returns the original with its media type. Hausteich passes through originals up to 50 MB and returns a clear error above that.
- If the Rinnsal is offline or does not answer within 10 seconds, Hausteich answers `503 Service Unavailable` with `Retry-After: 30` and no content.
- If the Rinnsal reports the original gone, Hausteich answers `410 Gone` with no content.
- The caller may retry later; it does not fall back to stored text automatically.
- Hausteich does not keep originals. Every fetch goes to the Rinnsal again.

### 6.4 MCP adapter

A small separate process offers three tools and adds nothing of its own:

- `search` calls 6.1.
- `get_item` calls 6.2 and returns the stored text.
- `get_original` calls 6.3. When the original is available it returns structured data containing the original bytes base64-encoded plus `media_type`, `title`, `extension`, `size`, `source` and `id`. When Hausteich answers `503`, it returns a structured error with `status: 503` and `retry_after_seconds`; when `410`, it returns `status: 410`. It never falls back to stored text.

### 6.5 Copies

`GET /v1/sources/{source}/items/{id}/copies`

The read is open on the home network. The answer lists every item whose `content_hash` equals this item's, across every source: source, kind, id, title, locator and parent. The list is computed for the request and is not stored on the items. An item with no `content_hash` returns only itself. A folder file, a mail attachment and a paperless document of one report come back together when their original bytes match. The attachment's parent is the message it arrived in.

## 7. Admin UI and dashboard

- Hausteich serves an owner-facing web UI on the local network. In the first cut it has no login; an owner login is deferred until after the first cut. It is not a search UI: applications still query through the interface in section 6.
- The UI shows pending Rinnsal registrations and lets the owner approve or deny them and edit the proposed source names.
- The dashboard lists registered Rinnsale and their sources with:
  - online or offline status and last seen;
  - number of items and chunks per source;
  - last item change per source;
  - total SQLite file size;
  - search traffic: number of searches and their latency, without storing query text;
  - failed authentication attempts.
- The owner can revoke a Rinnsal. Revoking deletes all sources it registered, all their items and chunks, and invalidates their tokens. The Rinnsal may register again. The owner can also revoke one source of a multi-source Rinnsal; that deletes only that source's items, chunks and token.
- The admin UI has no login, so every admin `POST` (approving or denying a registration, revoking a Rinnsal or a source) passes one cross-site check before it changes anything. The check does not apply to `/` or to `/v1`. A request with `Sec-Fetch-Site: cross-site` is rejected. A request that carries `Origin` is accepted only when every `Origin` is `https://` followed by the host the request was sent to, compared without regard to case and ignoring a trailing slash; an `Origin` that is not text is rejected. A request without `Origin` is accepted only when its form body carries the `csrf_token` field with the token the server mints once at startup and puts into every admin form as a hidden field. A rejected admin `POST` answers `403` and changes nothing.

## 8. Rules

- Hausteich never opens a connection: not to a source and not to a Rinnsal. Rinnsale and applications come to it.
- A Rinnsal reads its sources and never changes them. It hands out only what belongs to one of its own sources.
- Nothing in Hausteich or the MCP adapter sends data anywhere. An AI that uses the pond can read and has no tool that sends.
- Embeddings are computed on the server.
- Searches see committed data only and do not fail because a write is in progress (3.6).
- The search and index core can be replaced without changing the HTTP interfaces (section 5).
- All HTTP traffic uses TLS.
- In the first cut, read endpoints are open on the home network; only writes require source tokens.
- A Rinnsal is a long-running process. It registers, waits for approval, and exits if denied.

## 9. Done when

The first cut was reached with the Rinnsal for IMAP alone, with message bodies. The folder and paperless-ngx Rinnsale are built on this interface. They add `content_hash` and the copies read (6.5). Attachments are delivered by the IMAP Rinnsal (4.1); their delivery was not part of the first-cut acceptance. For the first cut:

- Everything from the mailbox is in the pond, and a second run delivers only what changed.
- An item deleted or moved in the mailbox is gone or moved in the pond after the next run.
- The owner finds five items he names in advance by describing them, each within the first ten hits.
- A changed item shows its new text in a search after the next run, and its old text no longer.
- Text in English, German, Spanish and Portuguese is searchable.
- With the Rinnsal running, the original of a hit can be fetched; with the Rinnsal stopped, the same request says so and the stored text is still there.
- Searches keep working while one or more Rinnsale write, and never show a half-updated item.
- A new Rinnsal registers, appears as pending in the admin UI, is approved, receives its tokens and can deliver items. A denied Rinnsal exits. A revoked Rinnsal's sources and items are gone and its tokens stop working.
- The dashboard shows online and offline Rinnsale, item counts, last changes and search traffic.

For each later Rinnsal, the same points apply in the order of section 4. With the Docling conversion process and the OCR process in place:

- A PDF or office file in a listed folder is found by its content, and no picture data is in the pond. A folder image file is not an item.
- A picture with at least 15 words of recognised text, in a mail, is found by words that are on it, and the picture comes back as the original.
- The same report is found as a folder file on two computers, as a mail attachment, and as a paperless document, by the copies read. A folder that the config newly excludes disappears from the pond on the next sync, and the file remains on disk.
- A text attachment, a converted PDF or office attachment, and a picture attachment with at least 15 words are found by their content. The original that comes back is that part, not the whole message.
- A forwarded message is found by its own text. An attachment inside it is found the same way, and its parent is the forwarded message.
- An archive file attached to a mail can be fetched as itself. A log, PDF or picture inside it, one level deep, is found by the same attachment rules.

## 10. Open questions

- How an item's privacy level later selects a language-model endpoint.
