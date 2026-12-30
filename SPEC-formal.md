# Hausteich formal specification

Formal version of [SPEC.md](SPEC.md) with numbered requirements. Unresolved questions remain in [SPEC.md](SPEC.md). Stack and assumptions: [STACK.md](STACK.md). Requirements derived for RAGite: [RAGITE.md](RAGITE.md).

Requirement IDs are stable. A removed requirement keeps its number and is not reused.

Where to read: [SPEC-INDEX.md](SPEC-INDEX.md) maps each section to its requirement range. To read one requirement without the file whole: `sed -n '/^\*\*REQ-45\*\*/,/^\*\*/p' SPEC-formal.md`; for its test case: `sed -n '/^## REQ-45$/,/^## REQ-46$/p' TESTSPEC.md`.

## 1. Goal of the first cut

The owner finds an old mail or document by describing it, faster than in his mail program or file manager.

Three kinds of parts, and one interface between each pair:

```
mailboxes       ──> Rinnsal for IMAP      ─┐
folders         ──> Rinnsal for folders   ─┼─intake──> Hausteich <──query── application
paperless-ngx   ──> Rinnsal for paperless ─┘
```

**REQ-1** Three Rinnsale each read one kind of source and deliver its items to the pond. They are built in this order: IMAP, folders, paperless-ngx. The first cut is the Rinnsal for IMAP. The folder and paperless-ngx Rinnsale are built. They use the same intake, and they add `content_hash` (REQ-120) and the copies read (REQ-122).

**REQ-2** Hausteich stores what it is handed, cuts it into chunks, embeds and indexes them, and answers queries.

**REQ-3** For the first cut, the application is an existing MCP client, through a thin MCP adapter that calls the query interface.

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

**REQ-4** A Rinnsal is a long-running process. On first start it registers with Hausteich, proposing its own name and one or more sources. Each source has a proposed name and a kind (`mail`, `file`, `document`). One Rinnsal process may register several sources; for example, the IMAP Rinnsal may propose several mailboxes as several sources.

**REQ-5** `POST /v1/registrations` takes the proposed Rinnsal name and sources. Hausteich stores the registration as pending and returns a registration id and a secret.

**REQ-6** The Rinnsal polls `GET /v1/registrations/{registration}` with `Authorization: Bearer <secret>`. The answer is `pending`, `approved` or `denied`.

**REQ-7** The owner uses the admin UI (section 7) to review a pending registration, edit the proposed source names, and approve or deny the Rinnsal.

**REQ-8** On approval, Hausteich creates the sources and returns them, each with its own token, in the registration answer. A Rinnsal sends a source's token as `Authorization: Bearer …` and can write only to that source. The Rinnsal stores its tokens locally.

**REQ-9** If the owner denies the registration, the Rinnsal stops trying and exits. If the owner revokes a Rinnsal, all sources and items it registered are deleted and its tokens stop working; the Rinnsal may register again. The owner may also revoke a single source of a multi-source Rinnsal; that deletes only that source's items, chunks and token, while the Rinnsal keeps its other sources.

**REQ-10** All HTTP traffic, including registration, intake, query, original fetches and the admin UI, uses TLS. Hausteich generates a self-signed certificate on first start. The admin browser accepts it once with a warning. Each Rinnsal is configured with the server URL and the certificate's SHA-256 fingerprint and pins it; no CA is installed on devices.

**REQ-128** `GET /v1/tls-fingerprint` returns the SHA-256 fingerprint of the server certificate as JSON, `{"sha256": "…"}`, with the fingerprint in lowercase hex. The read needs no token. The admin UI shows the same fingerprint, in lowercase hex and in colon-separated hex, so the owner can configure the Rinnsale and the MCP adapter with it.

### 3.2 Deliver an item

`PUT /v1/sources/{source}/items/{id}`

**REQ-11** Every Rinnsal sends the same common fields. Fields specific to one Rinnsal kind go in `fields`.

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

**REQ-12** `id` is the external id. The Rinnsal makes it up, and it stays the same for the life of the item, so that a later delivery of the same item replaces the earlier one. For mail it has to survive a move between folders.

**REQ-13** `version`, `format` and `text` are required. Everything else is optional, with one exception: an attachment item carries `"role": "attachment"` and must carry `parent`. Hausteich refuses an attachment item without `parent`, or with a `parent` it does not hold, with `422`. A Rinnsal therefore delivers a message before its attachment items, and a forwarded message or archive file before its own children.

**REQ-14** `parent` is stored on the child item. The children of an item are the items whose `parent` is its external id; no separate `children` field is sent or stored.

**REQ-15** `fields` is an object of custom fields for the Rinnsal kind. Its keys and values are defined by that Rinnsal; Hausteich stores and returns them and does not interpret them. For the IMAP Rinnsal, `fields` holds `recipients`, `thread`, `attachments` and `flags`.

**REQ-120** `content_hash` is the lowercase hex SHA-256 of the original bytes. Every Rinnsal sets it when it delivers an item. Hausteich stores it and matches it for the copies read (REQ-122). A patch that sets it leaves the text and the chunks as they are. A PUT with the same version refreshes only the five mutable things (REQ-17) and leaves a stored `content_hash` as stored, so an item that already exists receives a missing hash by patch. For a mail attachment the hash equals the attachment version (REQ-104). For a mailbox message it is the SHA-256 of the raw message, patched the next time the body is read; a flag change does not read the body. For a folder file it equals the file version (REQ-43). For a paperless document it is `original_checksum` when that value is 64 hex characters, and otherwise the SHA-256 of the uploaded file (REQ-49). The paperless Rinnsal does not write the hash back into the archive.

**REQ-16** `format` is one Hausteich can cut: `text/plain`, `text/markdown`, `text/html`, and `application/vnd.docling.document+json` for documents converted with Docling.

**REQ-17** `PUT /v1/sources/{source}/items/{id}` replaces the whole item. Same `version` as stored: the item's `author`, `container`, `tags`, `locator` and custom fields take the request's values and the item is updated in place, answer `200`; its `text`, `format`, `title`, `date`, `privacy`, `role`, `parent` and a stored `content_hash` stay as stored, and a request that changes none of the five writes nothing. New external id: `201`. Known external id with a new `version`: the stored text, all item fields (common and custom) and chunks are replaced as a whole, `200`. When and how often a Rinnsal looks for changes is its own business.

**REQ-119** `PATCH /v1/sources/{source}/items/{id}` updates one stored item. The caller is the source token. The body is any subset of the item attributes. An omitted attribute stays as stored. A present attribute replaces that value. `fields` merges one level: a present key replaces that custom field and the other custom fields stay. The call does not create an item. An unknown item answers `404`. A body that is not a JSON object answers `422` and changes nothing. Sending `text`, `format` or `title` rebuilds the chunks. Any other attribute, including `version`, `content_hash` and `fields`, leaves the text and the chunks as they are. Hausteich stores a custom field as it is given and does not interpret it.

**REQ-18** A delivery or a patch returns when the item is searchable. There is no queue in the first cut.

**REQ-19** `privacy` is a label on the item, set by the Rinnsal. Its values are `default` and `sensitive`; the default is `default`. Hausteich stores it and returns it with the item and in search hits. It does not interpret it.

**REQ-20** Knowledge about the source stays in the Rinnsal: it decodes MIME, reads a file, asks the archive, and decides what the text is. Hausteich cuts and indexes what it gets, and never sees a PDF or an office file.

**REQ-21** The IMAP Rinnsal lists all attachments in its custom `fields.attachments`. A supported attachment is also delivered as a child item when it passes the relevance rules in 4.1; skipped and unsupported attachments stay in the manifest only.

**REQ-22** No picture data goes into the pond (4.5).

### 3.3 Remove an item

**REQ-23** `DELETE /v1/sources/{source}/items/{id}` removes the item and its chunks. Removing an unknown id answers `204` as well. Removing an item removes every descendant: the items that name it as `parent`, and the items that name those as `parent`, to any depth.

### 3.4 What does the pond have?

**REQ-24** `GET /v1/sources/{source}/items?after={id}&limit={n}` lists one source's items in id order, page by page. Each entry carries the stored attributes except `text` and `format`: `id`, `version`, `title`, `author`, `date`, `container`, `tags`, `privacy`, `role`, `parent`, `locator`, `content_hash` and `fields`. Chunks are not included. A Rinnsal compares this list with each of its sources to find what is new, changed or gone, so it needs no state of its own. `GET /v1/sources/{source}/items/{id}` still returns the stored text and the format.

### 3.5 Hand out an original

**REQ-25** Hausteich never opens a connection, not to a source and not to a Rinnsal. A Rinnsal is a long-running process and stays connected while it runs, waiting to be asked.

**REQ-26** `GET /v1/sources/{source}/fetches` waits until an application asks for an original from this source, and then answers with a fetch id, the external id and the locator the Rinnsal stored. A Rinnsal holds this call open for each of its sources. While the call is open, that source is online; when it ends, the source is offline. The admin UI shows this status.

**REQ-121** Each source keeps one long-poll open while an original is delivered. A task that arrives on that poll is queued, and the next long-poll is opened at once. A second idle poll is not registered, because the newest waiter would take the task. A fetch that finds no waiter answers `503` with `Retry-After` and an empty body. A busy database answers `503` with a JSON body. The two answers stay distinct. Every Rinnsal uses this loop.

**REQ-27** `PUT /v1/sources/{source}/fetches/{fetch}` delivers the original, with its media type, or says that it is gone.

**REQ-28** A Rinnsal hands out only items of its own sources, and it checks every request against its own limits: the folders it was given, its mailbox, its archive. It does not trust a locator just because Hausteich sent it.

**REQ-29** A Rinnsal is expected to be online while its process runs. If the process stops, its computer is off or it cannot reach Hausteich, it is offline: the dashboard shows that, and fetches for its sources report the original unavailable while the stored text remains searchable.

### 3.6 Writes and searches at the same time

**REQ-30** Hausteich serves searches while Rinnsale write. A search sees only committed state: either the previous version of an item or the new one, never a half-updated item.

**REQ-31** More than one Rinnsal may deliver items at the same time. Hausteich uses SQLite in WAL mode, so searches run concurrently with a write transaction. SQLite serializes write transactions; multiple writer connections may attempt writes, and Hausteich retries when SQLite reports the database is busy. A search does not fail because a write is in progress.

## 4. The Rinnsale

**REQ-32** Every Rinnsal is a long-running process. It compares each of its sources with the pond's list (3.4), delivers what is new or changed and removes what is gone, and stays connected to hand out originals (3.5): the raw message, the file, the archived document. It holds the credentials for its sources; Hausteich never does. A Rinnsal is expected to be online while its process runs. It is offline when its process stops, its computer is off or it cannot reach Hausteich, for example on a laptop that is switched off; then only the stored text is available.

Sections 4.1 to 4.5 are built and detailed: the IMAP Rinnsal (4.1), the folder Rinnsal (4.2), the paperless-ngx Rinnsal (4.3), the Docling conversion process (4.4) and pictures (4.5). The Docling client, the page counter, the archive opener, the fetch long-poll, content hashing and the comparison with the pond list are one shared library (REQ-126). Each Rinnsal calls it and keeps only the walk of its own sources.

**REQ-126** The Docling client, the page counter, the archive opener, the fetch long-poll, content hashing and the comparison with the pond list are one shared library. Each Rinnsal calls it and keeps only the walk of its own sources.

**REQ-129** Each Rinnsal keeps its approved sources and their tokens in its state file. A missing state file means no stored state. The state file is written by writing a temporary file beside it and renaming it into place, so an interrupted write leaves the previous file. On Unix the file is owner-only (`0600`), and a directory the write creates for it is owner-only (`0700`). A directory that already exists keeps its permissions.

### 4.1 IMAP

**REQ-33** One source per mailbox. A single IMAP Rinnsal process may register several mailboxes as several sources. Reads only; it never changes, moves or deletes a message.

**REQ-34** Item id: stable across folder moves. Version: changes when the folder changes. IMAP flags do not change it.

**REQ-35** Text: the HTML part as `text/html` when present, otherwise the plain-text part as `text/plain`; quoted replies and signatures are kept unchanged. Title: the subject. Author: from the headers, date: from the headers, container: the folder, locator: the message id. Custom fields: `recipients` from the headers, `thread` from the reference headers, `attachments`, and `flags` (the IMAP flags). Tags are not the flags.

**REQ-36** The parts `mail-parser` lists as attachments are the attachment set. The part chosen as the message body is not one of them. Every attachment is listed in `fields.attachments` with its name, media type and size. The first cut delivered no attachment items; attachment items are delivered under REQ-37, REQ-38 and REQ-101 to REQ-110.

**REQ-37** A PDF or office file attachment is delivered when Docling conversion succeeds (4.4, REQ-113). A text attachment is delivered in a format Hausteich cuts (REQ-106).

**REQ-38** A picture, attached or embedded, is delivered only when OCR recognises at least 15 words of text (4.5, REQ-115). The 15-word rule is the only relevance rule; a more sophisticated classifier is future work.

**REQ-39** Any other attachment stays in `fields.attachments` only and is not sent to Docling.

**REQ-40** A picture the message only links to is never loaded.

**REQ-101** With Docling and OCR in place, an attachment item carries `role: attachment` and names its parent: the mailbox message, the forwarded message, or the archive file it belongs to.

**REQ-102** Each attachment list entry has `name`, `media_type`, `size` and `id`. The name is the filename, otherwise the Content-Id, otherwise `attachment-N`. A second sibling with the same name gets `-2`, then `-3`, in MIME order for a message and in archive order for an archive file. The `id` is the parent's external id, then `~`, then the lowercase hex SHA-256 of the disambiguated name. It is written when the parent is delivered. A missing item means the attachment stayed in the list only. The parent is not written again after conversion.

**REQ-103** A file or picture attachment item has no `fields`. Its title is the manifest name. Its author, date, container, tags and privacy are copied from the message the part belongs to. For a part taken from a forwarded message, author and date come from that forwarded message when it has them, and otherwise from the mailbox message; container, tags and privacy come from the mailbox message. The forwarded subject is not copied onto a file or picture.

**REQ-104** The version of an attachment item is the SHA-256 of its decoded bytes. The same version stays in place, and Docling and OCR are not called again for it. Changed bytes are delivered again under the same id. A part that has no item yet is tried again the next time the message body is read, including a child whose parent's bytes are unchanged. A sync that sees the same folder does not fetch the body. A flag change patches `fields.flags` and does not fetch the body. The Rinnsal compares the mailbox flags with `fields.flags` on the pond list and sends that patch only when they differ, ignoring order. A restart uses that same comparison. The original of an attachment item is that part's decoded bytes and media type. A part larger than 50 MB stays in the list and is not sent to Docling or OCR.

**REQ-105** The Rinnsal recomputes attachment ids from the mailbox. Message items are reconciled against the mailbox. Attachment items are reconciled against the attachments of their parent. An attachment that disappeared is deleted. A different version is a full delivery. A folder change that leaves the part bytes the same updates the message and leaves its attachment items in place. A flag change patches `fields.flags` and leaves the message and its attachment items in place.

**REQ-106** A listed part becomes an attachment item as follows. `text/plain`, `text/markdown` and `text/html` keep that type. Any other `text/*` part is delivered as `text/plain`. A text part with no characters stays in the list. `application/pdf` and an office document type (Word, Excel, PowerPoint, OpenDocument, RTF) are sent to Docling and delivered only when Docling returns a document. A picture (`image/*`) is delivered only when OCR recognises at least 15 words, as `text/plain`. There is no deduplication across messages. Every other part stays in the list and is not sent to Docling.

**REQ-107** A `message/rfc822` or `message/global` part is delivered as an attachment item even when its body is empty. Its parent is the message item that carried it. Its text is chosen like a mailbox message, and is empty when the nested message has no body. Its title is the forwarded subject, or the wrapper's list name when there is no subject. Author and date come from its own headers. It carries `recipients`, `thread` and `attachments` from the nested message. Its original is the nested-message part. Its attachments are its children. The walk stops where the parser stops: nesting depth 64, 10,000 parts, or 3 transfer-encoded nested messages. A wrapper the parser did not open is not delivered. It is one list entry and is not walked, and the parts inside it are not items.

**REQ-108** An archive file is a zip, a tar, or a tar compressed with gzip, bzip2 or xz, recognized by a case-insensitive filename suffix: `.zip`, `.tar`, `.tgz`, `.tar.gz`, `.tar.bz2`, `.tbz2`, `.tar.xz`, `.txz`. A lone `.gz` is not an archive file. 7z and rar are not opened. It is an attachment item whose parent is the message it was attached to. Its original is the file bytes and the part's media type. Its text is `text/plain`, one member path per line, in archive order. It carries `fields.attachments` for those members and no other custom fields. Author, date, container, tags and privacy are copied the same way as for any other attachment of that message. A delivered member's parent is the archive file, and the member copies the archive file's author, date, container, tags and privacy.

**REQ-109** Only one level of an archive file is opened. A `.tar.gz` is one archive file. A member that is itself an archive file is listed and is not opened and not delivered. A mail file inside an archive file is not walked. A member's name is its path, with `\` stored as `/` and a leading `/` dropped. Directory entries and links are omitted, links are not followed, and the name is never used as a filesystem path.

**REQ-110** A member is typed by its filename extension, compared case-insensitively. `.txt`, `.log`, `.csv`, `.json` and `.xml` are `text/plain`. `.md` is `text/markdown`. `.html` and `.htm` are `text/html`. A name with no extension is `text/plain` when the bytes contain no NUL byte, and stays listed otherwise. Text members are decoded as UTF-8, with the Unicode replacement character where the bytes are not UTF-8. A text member with no characters stays listed. `.pdf`, `.doc`, `.docx`, `.xls`, `.xlsx`, `.ppt`, `.pptx`, `.odt`, `.ods`, `.odp` and `.rtf` go to Docling. `.png`, `.jpg`, `.jpeg`, `.gif`, `.tif`, `.tiff`, `.webp` and `.bmp` go through the 15-word rule. Every other member stays listed. Opening stops after 1000 file members, or when the next member would make the summed size exceed 200 MB. The declared size is not trusted (REQ-125). For mail the member limit is 50 MB, and an archive file above 50 MB stays listed and is not opened. An archive file that cannot be read, including an encrypted one, is still delivered, with an empty listing, so the file itself can be fetched.

**REQ-125** The archive opener is shared. A member whose declared size is above the caller's member limit is listed and its bytes are not read. A member inside that limit is read only up to one byte past the limit. When the bytes read exceed the limit, the member is listed and not delivered. The summed size counts the greater of the declared size and the bytes actually read. The member that would cross the member count or the 200 MB sum, and every member after it, is left out of the listing. Zip and tar follow this rule, including a tar size that disagrees with its header. Page counting (REQ-114) uses this same bounded read. Mail passes a member limit of 50 MB (REQ-110). A folder archive passes the configured `max_file_bytes` (REQ-123).

**REQ-111** Attachment items, forwarded messages and archive files belong to the mail source. A search filtered with kind `mail` returns them together with messages. No role filter is added.

### 4.2 Folders on a computer

**REQ-41** One process runs on each computer. The config names the computer. Each listed root is one source of kind `file`. The root has a name and a path. The proposed source name is the computer name, a space, and the root name. A root may be the home directory. A root whose path is `/`, or a parent of the home directory, is refused. A root that is a symlink is followed, unless its target is `/` or a parent of the home directory, which is refused. The example config holds the roots, the directory blacklist, the skip-name list, `max_file_bytes` of 25000000 and `sync_interval_secs` of 300, and the same Hausteich and Docling settings as the IMAP Rinnsal. The example blacklist lists `GitHub`. The example skip-names are `id_rsa`, `id_dsa`, `id_ecdsa`, `id_ed25519`, `credentials.json`, `secrets.json`, and the suffixes `.pem`, `.key`, `.p12`, `.pfx`, `.kdbx` and `.env`. The code contains none of those names or that size. A missing config file, or a missing one of these keys, keeps the process from starting.

**REQ-42** A path is skipped when any component's name starts with `.`, including everything under it. A blacklist entry matches a directory component, case-sensitively, and that directory is skipped. A skip-name matches a file name without regard to case: an exact name, or a name that ends with one of the suffixes. Devices, sockets and fifos are skipped. Symlinks are followed, including a symlink that leaves the root, and the target is checked with these same rules. The id is the path the walk saw. A cycle is walked once. A symlink whose target is `/`, or a parent of the home directory, is skipped.

**REQ-43** A qualifying file is one item. A directory is a container. The external id is the path below the root, with `/` between components, carried as one percent-encoded path segment. The title is the file name. The container is the directory below the root, and it is empty when the file sits directly in the root. The date is the modification time. Author and tags are empty. Privacy stays `default`. The locator is the computer name, `://`, and the walked path, as in `laptop://docs/report.pdf`. The resolved path is not stored. The version is the SHA-256 of the file bytes, and `content_hash` is that same value (REQ-120). `fields` holds `size` and `modified`. A later sync reads the file only when the size or the modification time differs from those stored values, or when the pond has no item for that id. The same bytes keep the same version, so Docling is not called again. A renamed or moved file is a new id, and the old id is removed. Size and modification time come from the file, or from the symlink target when the walk followed a link. To hand out an original, the Rinnsal walks the id from the root and applies the current rules. It does not open the locator as a filesystem path. When the walk is excluded, the target is gone, or the file no longer qualifies, the original is gone.

**REQ-44** Plain text, Markdown and HTML use the member types in REQ-110, including a file with no extension whose bytes contain no NUL. Text is decoded as UTF-8, with the Unicode replacement character where the bytes are not UTF-8. A PDF or office file goes through Docling (REQ-112) and is that file's item. A file that is not one of these, and is not an image file (REQ-46) or an archive file (REQ-123), is not delivered. A file with no bytes is not delivered. A file larger than `max_file_bytes` is not delivered.

**REQ-45** A file that cannot be read, and a PDF or office file that Docling does not convert, leaves no item and is tried again on the next sync. The Docling call is the one in REQ-112.

**REQ-46** An image file, recognized by the picture suffixes in REQ-110, is not an item and is not sent to Docling or OCR.

**REQ-123** An archive file uses the suffixes and the member rules in REQ-108, REQ-109 and REQ-125: one level, names, nesting and links. It is an item even when it is larger than `max_file_bytes`. Hausteich still refuses to pass through an original above 50 MB (REQ-69). Its text is the member paths, one per line, and it carries `fields.attachments`. A member is classified as a loose file in this section, not by the mail 15-word rule. A delivered member's id is the archive path, `/`, and the member path. Its parent is the archive, its role is `attachment`, its title is the member path, and its author, date, container, tags and privacy are copied from the archive item. An image member, a member larger than `max_file_bytes`, and any other member that does not qualify stays in the listing. Opening uses REQ-125 with this file's member limit in place of the mail limit of 50 MB, and stops after 1000 file members or a summed 200 MB. An archive that cannot be read is delivered with an empty listing.

**REQ-124** On each sync the Rinnsal deletes every item the current rules would not deliver. That includes a new blacklist entry, a new skip-name, a lower size limit, a root removed from the config, and a file that is gone. Deleting an archive item removes its members (REQ-23). A removed root leaves its source registered until the owner revokes it. The Rinnsal still deletes that source's items with the token it holds. When an exclusion is taken out, a later sync delivers the file again. The file remains on disk.

### 4.3 paperless-ngx

**REQ-47** Its own long-running process beside the archive. It registers one source of kind `document`. The proposed name comes from the config; the example uses `paperless`. It authenticates to the archive with a token and only reads. It is not a plugin inside paperless-ngx. The config holds the archive base URL, the token, and the same Hausteich connection, state file and sync interval as the IMAP Rinnsal. The example uses `sync_interval_secs` of 300. It uses the shared long-poll (REQ-121), content hash (REQ-120) and pond comparison (REQ-32). It does not open archive files.

**REQ-48** One item per archive document id, using the latest file version. The version is `modified`. The Rinnsal reads the documents the token can see and skips the trash. A document that leaves that list is deleted from the pond. A document restored from the trash is delivered again on the next sync.

**REQ-49** The text is the archive's extracted `content`, as `text/plain`. Empty content is still delivered. The title is the document title. The author is the correspondent's name, and it is empty when the document has none. The date is `created`. The tags are the tag names. The container is the storage path's name, and it is empty when the document has none. The locator is `{archive base URL}/documents/{id}/`. The original is the uploaded file (`original=true`), loaded by the document id. `fields.document_type` is the document type's name. The archive's own custom fields stay in the archive. `content_hash` follows REQ-120. These documents are not sent to Docling (REQ-53).

**REQ-130** A correspondent, tag, storage path or document type can be renamed or deleted without the document's `modified` changing. A later sync compares the stored author, tags, container and document type with the names the archive lists now and delivers the document again when they differ, even though `modified` did not change. When `paperless.url` changes, the stored locators name the old URL. A later sync compares each stored locator with the locator for the configured URL and delivers the document again when they differ, so the stored locators name the configured URL. A correspondent, tag, storage path or document type that the archive answers `404` for has no name: the author or the container is empty, that tag is left out, or `fields.document_type` is absent. The document is still delivered, and the sync does not fail.

### 4.4 Docling conversion process

**REQ-50** Docling conversion is a separate process, not part of a Rinnsal or Hausteich: it runs on the home server, takes a document and returns a Docling document. It is pinned to docling-serve v1.43.0, the CPU image. The search core accepts any `DoclingDocument`, records its schema version, and warns on an unknown version.

**REQ-51** A Rinnsal sends a PDF or office file there and delivers the result with the format `application/vnd.docling.document+json` (REQ-113). Text files are delivered as they are and are not sent there. A picture on its own goes to the OCR process (4.5, REQ-115). A folder image file is not sent (REQ-46).

**REQ-52** If the process is not reachable, returns an error, or does not finish within its budget (REQ-114), the Rinnsal leaves that part in the list. For mail it tries again the next time it reads the message body and the part has no item yet (REQ-104). For a folder file it tries again on the next sync while the pond has no item (REQ-45).

**REQ-112** The Rinnsal submits one file to `POST /v1/convert/file/async` and polls until the task finishes. Documents and pictures share one queue in that process, so one file is in flight at a time. Another Rinnsal process may have its own call in flight. The home server sets `DOCLING_SERVE_API_KEY`. The Rinnsal sends it as `X-Api-Key`, keeps it with its source credentials, and never logs it. Hausteich never sees it. Remote services stay disabled, and callbacks stay disabled. A folder image file is not sent (REQ-46).

**REQ-113** A PDF or office file is requested with `to_formats=json`, `image_export_mode=placeholder`, `include_images=false`, `do_ocr=true`, `force_ocr=false`, `ocr_preset=easyocr`, `ocr_lang` of `en`, `de`, `es` and `pt`, `pipeline=standard`, `do_pdf_heading_hierarchy=true` and `table_mode=accurate`. Picture description, picture classification, chart extraction, formula enrichment and Docling's own chunker stay off. The PDF backend stays the server default. The delivered text is `document.json_content` when `status` is `success`. Any other status is a failure.

**REQ-114** The Rinnsal sets `document_timeout` for that call and stops waiting at the same moment. The budget is 30 seconds per page, at least 1 minute, and at most 20 minutes. A PDF contributes the `/Count` of its page tree, read without rendering. The Rinnsal does not look inside pages for embedded images. An image contributes one page. PowerPoint and ODP contribute one page per slide, counted from the slides in the file. Word, ODT and RTF contribute the page count stored in the file. A spreadsheet contributes one page per 500 used rows, and at least one page for each non-empty sheet. When a count or used range cannot be read, or a stored page count is missing or zero, the budget is the 20-minute ceiling.

**REQ-53** The archive's documents do not need Docling conversion: paperless-ngx has their text already.

### 4.5 Pictures

**REQ-54** No picture data goes into the pond. A Docling document can carry its pictures as embedded data. A Rinnsal removes them before it delivers the document. The Docling conversion process may also drop pictures it finds in a PDF. The pond holds text only.

**REQ-55** OCR is a separate process, not part of a Rinnsal or Hausteich. A Rinnsal sends pictures to it and receives the recognised text. The Docling conversion process uses it for scanned pages and pictures inside documents. The first implementation uses the same docling-serve call as REQ-112, with `to_formats=text` and the same OCR settings (REQ-115).

**REQ-56** Text in a picture inside a document is read by OCR and is part of that document's text. The original of the document, with its pictures, is fetched through the Rinnsal as for any item (3.5).

**REQ-57** A picture by itself is a picture attached to or embedded in a mail, a forwarded message or a mail archive file. The Rinnsal sends it to the OCR process. If OCR recognises at least 15 words of text, it becomes an item of its own: its text is what was read, its `parent` is the item it belongs to (REQ-101), and its original is the picture. A picture below that threshold is not delivered. An OCR error leaves the picture in the list (REQ-52). A folder image file is not sent (REQ-46). An image member of a folder archive stays in that archive's listing and is not delivered (REQ-123).

**REQ-115** A picture on its own uses the same async call as REQ-112 with `to_formats=text` and the same OCR settings (`ocr_preset=easyocr`, `ocr_lang` of `en`, `de`, `es` and `pt`). The 15-word count is on `text_content`. That Docling document is not stored. Its budget is the one-page budget (REQ-114).

**REQ-58** A Rinnsal uses the pictures a message or file contains. It never loads a picture from an address a mail links to.

## 5. Cutting and indexing

**REQ-59** Hausteich cuts an item into chunks by its format. Chunking belongs to Hausteich; it uses RAGite's built-in cutters where they suffice. A small change to a built-in cutter is made in RAGite; a large change or a new cutter is made in Hausteich. RAGite's built-in chunk length, overlap and heading rules are not binding for Hausteich.

**REQ-60** The title is context for every chunk of the item: it is the outermost heading-path entry of every chunk, embedded and full-text indexed together with the chunk, but not part of the returned chunk text. An item without a title adds no entry. For a Docling document, the item title sits above the document's own heading path.

**REQ-61** Embeddings are computed locally on the CPU by the built-in RAGite model. The first cut enables the `ragite-models` feature `potion-multilingual-128M`, which supports English, German, Spanish and Portuguese. The table's model descriptor stores its id, dimension and maximum cosine distance; the built-in default cutoff is 1.0 until calibrated privately.

**REQ-62** Source, author, date and container are usable as filters. Custom fields are stored and returned with the item.

**REQ-63** The search and index core sits behind an internal boundary in Hausteich. RAGite is the first implementation; it can be replaced without changing the intake interface, the query interface or the MCP adapter. Hausteich bundles SQLite and owns the connection and transaction; RAGite uses that context and never opens or commits.

How this maps onto RAGite, and what RAGite has to change, is in [RAGITE.md](RAGITE.md) and [STACK.md](STACK.md).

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

**REQ-64** `POST /v1/search` takes a query, filters and a limit. The filters are `sources`, `kinds`, `author`, `after`, `before` and `container`. All six narrow candidates before ranking. `sources`, `kinds`, `author` and `container` use equality or `IN`; `after` is inclusive and `before` exclusive, both ISO-8601 UTC dates. `kinds` is the source kind, so `mail` includes a mailbox's messages, forwarded messages, archive files and other attachment items.

**REQ-65** The answer is a list of hits, best first. A search returns one hit per item, with up to three best passages ordered by score; the item score is its best chunk score. Thread grouping is not done in the first cut. Hausteich uses RAGite's grouped document-level search surface for this answer. Each hit has the chunk text, a score, and the item it belongs to with all its metadata fields, common and custom: source, id, version, format, title, author, date, container, tags, privacy, role, parent, locator, content hash and custom fields.

**REQ-66** A search needs no language model.

**REQ-67** In the first cut an application needs no token for reading: search, get item, get original, the item list and the copies read are open on the home network. A read that carries a bearer token must carry the token of the source it reads: Hausteich answers `401` for a token it does not know and `403` for another source's token. Writes require source tokens.

### 6.2 Fetch an item

**REQ-68** `GET /v1/sources/{source}/items/{id}` returns the stored text and all fields of one item.

### 6.3 Fetch the original

`GET /v1/sources/{source}/items/{id}/original`

**REQ-69** If the source's Rinnsal is online, Hausteich passes the request on (3.5), waits 10 seconds, and returns the original with its media type. Hausteich passes through originals up to 50 MB and returns a clear error above that.

**REQ-70** If the Rinnsal is offline or does not answer within 10 seconds, Hausteich answers `503 Service Unavailable` with `Retry-After: 30` and no content. If the Rinnsal reports the original gone, Hausteich answers `410 Gone` with no content. The caller may retry later; it does not fall back to stored text automatically.

**REQ-71** Hausteich does not keep originals. Every fetch goes to the Rinnsal again.

### 6.4 MCP adapter

**REQ-72** A small separate process offers three tools and adds nothing of its own.

**REQ-73** `search` calls 6.1.

**REQ-74** `get_item` calls 6.2 and returns the stored text.

**REQ-75** `get_original` calls 6.3. When the original is available it returns structured data containing the original bytes base64-encoded plus `media_type`, `title`, `extension`, `size`, `source` and `id`. When Hausteich answers `503`, it returns a structured error with `status: 503` and `retry_after_seconds`; when `410`, it returns `status: 410`. It never falls back to stored text.

### 6.5 Copies

`GET /v1/sources/{source}/items/{id}/copies`

**REQ-122** The read is open on the home network. The answer lists every item whose `content_hash` equals this item's, across every source: source, kind, id, title, locator and parent. The list is computed for the request and is not stored on the items. An item with no `content_hash` returns only itself. A folder file, a mail attachment and a paperless document of one report come back together when their original bytes match. The attachment's parent is the message it arrived in. The MCP adapter does not add a tool for this read.

## 7. Admin UI and dashboard

**REQ-76** Hausteich serves an owner-facing web UI on the local network. In the first cut it has no login; an owner login is deferred until after the first cut. It is not a search UI: applications still query through the interface in section 6.

**REQ-77** The UI shows pending Rinnsal registrations and lets the owner approve or deny them and edit the proposed source names.

**REQ-78** The dashboard lists registered Rinnsale and their sources with:

- online or offline status and last seen;
- number of items and chunks per source;
- last item change per source;
- total SQLite file size;
- search traffic: number of searches and their latency, without storing query text;
- failed authentication attempts.

**REQ-79** The owner can revoke a Rinnsal. Revoking deletes all sources it registered, all their items and chunks, and invalidates their tokens. The Rinnsal may register again. The owner can also revoke one source of a multi-source Rinnsal; that deletes only that source's items, chunks and token.

**REQ-131** The admin UI has no login, so every admin `POST` (approving or denying a registration, revoking a Rinnsal or a source) passes one cross-site check before it changes anything. The check does not apply to `/` or to `/v1`. A request with `Sec-Fetch-Site: cross-site` is rejected. A request that carries `Origin` is accepted only when every `Origin` is `https://` followed by the host the request was sent to, compared without regard to case and ignoring a trailing slash; an `Origin` that is not text is rejected. A request without `Origin` is accepted only when its form body carries the `csrf_token` field with the token the server mints once at startup and puts into every admin form as a hidden field. A rejected admin `POST` answers `403` and changes nothing.

## 8. Rules

**REQ-80** Hausteich never opens a connection: not to a source and not to a Rinnsal. Rinnsale and applications come to it.

**REQ-81** A Rinnsal reads its sources and never changes them. It hands out only what belongs to one of its own sources.

**REQ-82** Nothing in Hausteich or the MCP adapter sends data anywhere. An AI that uses the pond can read and has no tool that sends.

**REQ-83** Embeddings are computed on the server.

**REQ-84** Searches see committed data only and do not fail because a write is in progress (3.6).

**REQ-85** The search and index core can be replaced without changing the HTTP interfaces (section 5).

**REQ-86** All HTTP traffic uses TLS. In the first cut, read endpoints are open on the home network; only writes require source tokens.

**REQ-87** A Rinnsal is a long-running process. It registers, waits for approval, and exits if denied.

## 9. Done when

**REQ-88** The first cut was reached with the Rinnsal for IMAP alone, with message bodies. The folder and paperless-ngx Rinnsale are built on this interface. They add `content_hash` (REQ-120) and the copies read (REQ-122). Attachments are delivered by the IMAP Rinnsal (4.1); their delivery was not part of the first-cut acceptance.

For the first cut:

**REQ-89** Everything from the mailbox is in the pond, and a second run delivers only what changed.

**REQ-90** An item deleted or moved in the mailbox is gone or moved in the pond after the next run.

**REQ-91** The owner finds five items he names in advance by describing them, each within the first ten hits.

**REQ-92** A changed item shows its new text in a search after the next run, and its old text no longer.

**REQ-93** Text in English, German, Spanish and Portuguese is searchable.

**REQ-94** With the Rinnsal running, the original of a hit can be fetched; with the Rinnsal stopped, the request returns `503` with `Retry-After` and the stored text remains available through 6.2.

**REQ-95** Searches keep working while one or more Rinnsale write, and never show a half-updated item.

**REQ-96** A new Rinnsal registers, appears as pending in the admin UI, is approved, receives its tokens and can deliver items. A denied Rinnsal exits. A revoked Rinnsal's sources and items are gone and its tokens stop working.

**REQ-97** The dashboard shows online and offline Rinnsale, item counts, last changes and search traffic.

**REQ-98** For each later Rinnsal, the same points apply in the order of section 4.

**REQ-99** With the Docling conversion process and OCR process in place, a PDF or office file in a listed folder is found by its content, and no picture data is in the pond. A folder image file is not an item.

**REQ-100** With the Docling conversion process and OCR process in place, a picture with at least 15 words of recognised text, in a mail, is found by words that are on it, and the picture comes back as the original.

**REQ-127** The same report is found as a folder file on two computers, as a mail attachment, and as a paperless document, by the copies read (REQ-122). A folder that the config newly excludes disappears from the pond on the next sync, and the file remains on disk (REQ-124).

**REQ-116** With Docling and OCR in place, a text attachment, a converted PDF or office attachment, and a picture attachment with at least 15 words are found by their content, and the original that comes back is that part.

**REQ-117** With Docling and OCR in place, a forwarded message is found by its own text, and an attachment inside it is found the same way with the forwarded message as parent.

**REQ-118** With Docling and OCR in place, an archive file attached to a mail can be fetched as itself, and a log, PDF or picture inside it, one level deep, is found by the same attachment rules.
