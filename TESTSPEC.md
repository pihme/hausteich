# Hausteich test specification

Status: version 1. The cases in this file are the acceptance tests. Cases carry stable IDs (`TC-n`). Tests cite these IDs in the test name or a comment. A test may cite more than one case. New cases get the next free number. Removed numbers are not reused.

Each case checks the requirement in its heading. Headings follow [SPEC-formal.md](SPEC-formal.md). Terms are in [GLOSSARY.md](GLOSSARY.md). This file does not add requirements. The case IDs are TC-1 through TC-131.

Cases for `REQ-37` through `REQ-58`, `REQ-99` through `REQ-100`, `REQ-101` through `REQ-118`, `REQ-120`, and `REQ-122` through `REQ-127` are not part of the first-cut acceptance. They describe behaviour that is built.

The mapping from the RAGite requirements RAGITE-1 through RAGITE-19 to Hausteich tests and RAGite contract tests is in [RAGITE.md](RAGITE.md#test-coverage).

## Conventions

Tests stay offline. Mailboxes, documents, tokens and service responses are synthetic fixtures. No real accounts, tokens, mailboxes or live services.

Unless a case says otherwise:

- Hausteich uses a fresh SQLite database and a host-owned connection and transaction; the RAGite Rust library uses that context.
- HTTPS tests use a test certificate; certificate pinning tests use its SHA-256 fingerprint.
- Rinnsal tests use a long-running synthetic Rinnsal and synthetic source fixtures.
- "Fails" means the HTTP API returns an error or the Rust call returns an error, and stored state is unchanged unless the case says otherwise.
- Search tests use synthetic items and the built-in `potion-multilingual-128M` model.

## REQ-1

- **TC-1** The first-cut acceptance suite exercises the IMAP Rinnsal only; the folder and paperless-ngx Rinnsale are built and tested in their own crates, outside that suite.

## REQ-2

- **TC-2** A delivered item is stored, cut into Chunks, embedded, indexed and returned by search.

## REQ-3

- **TC-3** An MCP client calls the MCP adapter and gets search and item results through the query interface.

## REQ-4

- **TC-4** A Rinnsal registers with its name and one or more proposed sources, and one process may propose several mailboxes as several sources.

## REQ-5

- **TC-5** `POST /v1/registrations` stores a pending registration and returns a registration id and a secret.

## REQ-6

- **TC-6** Polling the registration with the secret returns `pending`, then `approved` or `denied`.

## REQ-7

- **TC-7** The owner sees a pending registration in the admin UI, can edit proposed source names, and can approve or deny it.

## REQ-8

- **TC-8** Approval creates the sources and returns one token per source; a source token can write only to its source and cannot write to another source.

## REQ-9

- **TC-9** A denied Rinnsal exits; revoking a Rinnsal deletes all its sources, items and chunks and invalidates its tokens; revoking one source deletes only that source's data and token.

## REQ-10

- **TC-10** Hausteich serves HTTPS with a generated self-signed certificate; the admin browser accepts the warning once; a Rinnsal configured with the server URL and SHA-256 fingerprint connects successfully and rejects a different fingerprint.

## REQ-11

- **TC-11** An item stores common fields and a Rinnsal-specific `fields` object; the custom fields are returned unchanged.

## REQ-12

- **TC-12** An external id stays the same across deliveries and mail folder moves, and a later delivery with the same id replaces the earlier item.

## REQ-13

- **TC-13** `version`, `format` and `text` are required; an attachment with `role: attachment` and a held `parent` is accepted; an attachment without `parent` or with an unknown `parent` is refused with `422`.

## REQ-14

- **TC-14** `parent` is stored on the child item; children are returned by the parent's external id and no `children` field is sent or stored.

## REQ-15

- **TC-15** The IMAP Rinnsal sends `recipients`, `thread` and `attachments` in `fields`; Hausteich stores and returns them without interpreting them.

## REQ-16

- **TC-16** `text/plain`, `text/markdown`, `text/html` and `application/vnd.docling.document+json` are accepted; an unaccepted format fails.

## REQ-17

- **TC-17** Re-delivery with the same version returns `200` and refreshes `author`, `container`, `tags`, `locator` and the custom fields while `text`, `format`, `title`, `date`, `privacy`, `role`, `parent` and a stored `content_hash` stay as stored; a new id returns `201`; a known id with a new version replaces the text, all common and custom fields, and chunks and returns `200`.

## REQ-18

- **TC-18** A delivery or a patch returns only after the item is searchable; no queue delays it.

## REQ-19

- **TC-19** `privacy` accepts `default` and `sensitive`; `default` is used when omitted; the value is returned with the item and in search hits and is not interpreted.

## REQ-20

- **TC-20** Hausteich receives text and never receives a PDF or office file; the Rinnsal decodes MIME and reads the source.

## REQ-21

- **TC-21** The IMAP Rinnsal lists all attachments in `fields.attachments`; a supported attachment is delivered as a child item only when the relevance rules pass; skipped and unsupported attachments stay in the manifest.

## REQ-22

- **TC-22** No picture data is stored in the pond.

## REQ-23

- **TC-23** Deleting an item removes it and its chunks; deleting an unknown id returns `204`; deleting a parent removes every descendant that names it through `parent`, to any depth.

## REQ-24

- **TC-24** The item list returns one source's items in id order with `after` and `limit`, page by page. Each entry carries the stored attributes except `text` and `format`. Reading one item still returns the text and the format. A list with no token is answered; one that carries a token Hausteich does not know is `401`, and one that carries another source's valid token is `403`.

## REQ-25

- **TC-25** Hausteich opens no connection to a source or Rinnsal; a Rinnsal stays connected while it runs and waits to be asked.

## REQ-26

- **TC-26** A Rinnsal holds `GET /v1/sources/{source}/fetches` open per source; when an application asks, it receives a fetch id, external id and locator; the source is online while the call is open and offline when it ends.

## REQ-27

- **TC-27** `PUT /v1/sources/{source}/fetches/{fetch}` delivers the original with its media type, or reports that it is gone.

## REQ-28

- **TC-28** A Rinnsal hands out only items of its own sources and checks every request against its own source limits; it does not trust a locator just because Hausteich sent it.

## REQ-29

- **TC-29** When a Rinnsal is offline, the dashboard shows it offline and fetches report the original unavailable while stored text remains searchable.

## REQ-30

- **TC-30** A search during a write sees only committed state, either the old or new item and never a half-updated item.

## REQ-31

- **TC-31** Under WAL, searches run concurrently with a write transaction; SQLite serializes write transactions; several writer connections may attempt writes and busy errors are reported for retry.

## REQ-32

- **TC-32** A long-running Rinnsal compares each source with the pond list, delivers changed items, removes gone items, holds source credentials and reports offline when stopped.

## REQ-33

- **TC-33** One IMAP source is one mailbox; one Rinnsal process may register several mailboxes as several sources; the Rinnsal never changes, moves or deletes a message.

## REQ-34

- **TC-34** An IMAP item id stays stable across folder moves; its version changes when the folder changes and stays the same when only the flags change.

## REQ-35

- **TC-35** IMAP items use the HTML part as `text/html` when present and the plain part as `text/plain` otherwise; quoted replies and signatures stay unchanged; title, author, date, container, message-id locator and custom fields are delivered, with the IMAP flags in `fields.flags` and not in tags.

## REQ-36

- **TC-36** The parts `mail-parser` lists as attachments, and not the chosen body, are listed in `fields.attachments` with name, media type and size. The first cut delivered no attachment items; attachment items are delivered under TC-37, TC-38 and TC-101 to TC-110.

## REQ-37

- **TC-37** A PDF or office attachment is delivered as an item when Docling conversion succeeds; a text attachment is delivered in a format Hausteich cuts.

## REQ-38

- **TC-38** A picture attachment is delivered only when OCR recognises at least 15 words.

## REQ-39

- **TC-39** An unsupported attachment stays in `fields.attachments` only and is not sent to Docling.

## REQ-40

- **TC-40** A picture the message only links to is never loaded.

## REQ-41

- **TC-41** One folder process runs on each computer. The config names the computer. Each root is one source of kind `file`. The proposed source name is the computer name, a space, and the root name. Home may be a root. A root of `/`, or a parent of home, is refused. A symlink root is followed, unless its target is `/` or a parent of home, which is refused. The example names and `25000000` are config, not code. A missing config file, or a missing required key, keeps the process from starting.

## REQ-42

- **TC-42** A path component whose name starts with `.`, and everything under it, is skipped. A blacklist entry matches a directory name, case-sensitively. A skip-name matches a file, without regard to case, by exact name or suffix. Devices, sockets and fifos are skipped. Symlinks are followed and may leave the root. The id is the path the walk saw. A cycle is walked once. A symlink whose target is `/`, or a parent of home, is skipped.

## REQ-43

- **TC-43** A folder item id is the path below the root. The version and `content_hash` are the SHA-256 of the file bytes. Size and modification time skip an unchanged file. A move is a delete and a new id. The locator is the computer name, `://`, and the walked path. The title is the file name, the date is the modification time, and author and tags are empty. An original fetch walks the id from the root and does not open the locator.

## REQ-44

- **TC-44** Folder text files use the mail member types, including a file with no extension and no NUL byte. A PDF or office file is that file's Docling document. A file that is none of these, and is not an image or an archive file, is not delivered. An empty file and a file over `max_file_bytes` are not delivered.

## REQ-45

- **TC-45** A folder file that cannot be read, and a PDF or office file that Docling does not convert, leaves no item and is tried again on the next sync.

## REQ-46

- **TC-46** A folder image file is not an item and is not sent to Docling or OCR.

## REQ-47

- **TC-47** The paperless-ngx Rinnsal is its own process, registers one document source, authenticates with a token, only reads, and is not a plugin. The example sync interval is 300 seconds. It does not open archive files.

## REQ-48

- **TC-48** A paperless-ngx item id is the document id and its version is `modified`. Only the latest file version is delivered. Trash is skipped. A document that leaves the visible list is deleted from the pond. A restored document is delivered again.

## REQ-49

- **TC-49** A paperless-ngx item carries the extracted content as `text/plain`, including empty content, the title, the correspondent or an empty author, the created date, the tag names, the storage path or an empty container, the document address, and the document type. A correspondent, tag, storage path or document type the archive answers `404` for is empty, not a failed sync: that reference has no name, the document is still delivered, and the other documents still sync. A later sync delivers the document again when a correspondent, tag, storage path, or document type name changed or disappeared, even though `modified` did not. The original is the upload. `content_hash` is `original_checksum` when that value is 64 hex characters, and otherwise the SHA-256 of the upload. The hash is not written back. Custom fields stay in the archive. A later sync stores the locator for the configured URL even when `modified` did not change.

## REQ-50

- **TC-50** Docling conversion runs in a separate process pinned to docling-serve v1.43.0; the search core accepts any DoclingDocument, records its schema version and warns on an unknown version.

## REQ-51

- **TC-51** A Rinnsal sends PDF or office files to Docling conversion and delivers the result with the Docling format; text files pass through; a picture on its own goes to OCR; a folder image file is not sent.

## REQ-52

- **TC-52** If Docling conversion is unreachable, returns an error, or exceeds its budget, the part stays in the list. Mail tries it again the next time the message body is read and the part has no item yet. A folder file is tried again on the next sync while the pond has no item.

## REQ-53

- **TC-53** paperless-ngx documents do not go through Docling conversion.

## REQ-54

- **TC-54** No picture data reaches the pond; the Rinnsal removes pictures from Docling documents and Docling conversion may also drop pictures found in a PDF.

## REQ-55

- **TC-55** OCR runs in a separate process using the docling-serve call with `to_formats=text` and the same OCR settings as document conversion.

## REQ-56

- **TC-56** OCR text in a picture inside a document is part of the document text; the document original with pictures is fetched through the Rinnsal.

## REQ-57

- **TC-57** A standalone picture in a mail, a forwarded message or a mail archive file becomes an item when OCR recognises at least 15 words, with the item it belongs to as `parent` and the picture as original; below the threshold, or on an OCR error, it is not delivered. A folder image file is not sent. An image member of a folder archive stays listed and is not delivered.

## REQ-58

- **TC-58** A Rinnsal uses only pictures the message or file contains and never loads a linked picture.

## REQ-59

- **TC-59** Hausteich cuts items into chunks, uses RAGite built-in cutters where they suffice and is not bound by RAGite built-in length, overlap or heading rules.

## REQ-60

- **TC-60** The item title is the outermost heading-path entry of every chunk, embedded and indexed with the chunk but not part of returned chunk text; a Docling title sits above the document heading path.

## REQ-61

- **TC-61** The first cut enables the built-in `potion-multilingual-128M` model through `ragite-models`; embeddings run locally on CPU; the table model descriptor stores id and dimension from `ragite-models` and Hausteich's calibrated cutoff 0.75 (the model default is 1.0), and the calibrated cutoff is applied to search.

## REQ-62

- **TC-62** Source, author, date and container are usable as filters; custom fields are stored and returned with the item.

## REQ-63

- **TC-63** The search core sits behind an internal boundary and can be replaced without changing HTTP interfaces; Hausteich bundles SQLite and owns the connection and transaction; RAGite never opens or commits.

## REQ-64

- **TC-64** `POST /v1/search` takes query, filters and limit; all six filters narrow candidates before ranking; equality/`IN` and inclusive/exclusive ISO-8601 UTC dates behave as specified. Kind `mail` includes messages and attachment items of a mail source.

## REQ-65

- **TC-65** Search returns one hit per item with up to three best passages, item score equal to best chunk score, no thread grouping, and all item metadata fields, including the content hash; Hausteich uses the grouped document-level surface.

## REQ-66

- **TC-66** Search works without a language model.

## REQ-67

- **TC-67** Search, get item, get original, the item list and the copies read are readable without an application token on the home network. A read that carries a bearer token must carry the token of the source it reads: Hausteich answers `401` for a token it does not know and `403` for another source's token. Writes require a source token.

## REQ-68

- **TC-68** `GET /v1/sources/{source}/items/{id}` returns the stored text and all fields of the item.

## REQ-69

- **TC-69** When the Rinnsal is online, `GET original` waits up to 10 seconds and returns the original with its media type; originals up to 50 MB pass through and larger ones return a clear error.

## REQ-70

- **TC-70** When the Rinnsal is offline or does not answer in 10 seconds, original fetch returns `503` with `Retry-After: 30`; a reported gone original returns `410 Gone`; neither carries content and neither falls back to stored text.

## REQ-71

- **TC-71** Hausteich keeps no originals; every original fetch goes to the Rinnsal again.

## REQ-72

- **TC-72** The MCP adapter is a separate process offering three tools and adds no behavior of its own.

## REQ-73

- **TC-73** MCP `search` calls the search interface and returns its hits.

## REQ-74

- **TC-74** MCP `get_item` calls the item endpoint and returns the stored text and fields.

## REQ-75

- **TC-75** MCP `get_original` returns base64 original bytes with media type, title, extension, size, source and id when available; on `503` it returns status and `retry_after_seconds`; on `410` it returns status `410`; it never falls back to stored text.

## REQ-76

- **TC-76** The admin UI is served on the local network, has no login in the first cut, is not a search UI and is separate from the query interface.

## REQ-77

- **TC-77** The admin UI shows pending registrations and lets the owner approve or deny them and edit proposed source names.

## REQ-78

- **TC-78** The dashboard shows online/offline and last seen, items and chunks per source, last item change, total SQLite size, search count and latency without query text, and failed authentication attempts.

## REQ-79

- **TC-79** The owner can revoke a Rinnsal or one source; revocation deletes the associated sources, items and chunks and invalidates tokens; a revoked Rinnsal may register again.

## REQ-80

- **TC-80** Hausteich opens no connection to a source or Rinnsal; Rinnsale and applications come to it.

## REQ-81

- **TC-81** A Rinnsal reads its sources and never changes them; it hands out only items of its own sources.

## REQ-82

- **TC-82** Nothing in Hausteich or the MCP adapter sends data anywhere; the AI has no tool that sends.

## REQ-83

- **TC-83** Embeddings are computed on the server.

## REQ-84

- **TC-84** Searches see committed data only and do not fail because a write is in progress.

## REQ-85

- **TC-85** The search and index core can be replaced without changing the HTTP interfaces.

## REQ-86

- **TC-86** All HTTP traffic uses TLS; in the first cut read endpoints are open on the home network and only writes require source tokens.

## REQ-87

- **TC-87** A Rinnsal is long-running, registers, waits for approval and exits if denied.

## REQ-88

- **TC-88** The first cut was the IMAP Rinnsal with message bodies. The folder and paperless-ngx Rinnsale are built on this interface and add `content_hash` and the copies read. Attachments are delivered; they were not part of first-cut acceptance.

## REQ-89

- **TC-89** Everything from the mailbox is in the pond and a second run delivers only what changed.

## REQ-90

- **TC-90** An item deleted or moved in the mailbox is gone or moved in the pond after the next run.

## REQ-91

- **TC-91** In the acceptance fixture, the owner finds five named items by describing them, each within the first ten hits.

## REQ-92

- **TC-92** A changed item shows its new text in search after the next run and its old text no longer appears.

## REQ-93

- **TC-93** Text in English, German, Spanish and Portuguese is searchable.

## REQ-94

- **TC-94** With the Rinnsal running an original can be fetched; with it stopped the request returns `503` with `Retry-After` and stored text remains available.

## REQ-95

- **TC-95** Searches keep working while one or more Rinnsale write and never show a half-updated item.

## REQ-96

- **TC-96** A new Rinnsal registers, appears pending in the admin UI, is approved, receives tokens and delivers items; a denied Rinnsal exits; a revoked Rinnsal's sources and items are gone and its tokens stop working.

## REQ-97

- **TC-97** The dashboard shows online and offline Rinnsale, item counts, last changes and search traffic.

## REQ-98

- **TC-98** Each later Rinnsal follows the same acceptance points in the order of section 4.

## REQ-99

- **TC-99** With Docling conversion and OCR in place, a PDF or office file in a listed folder is found by its content and no picture data is in the pond. A folder image file is not an item.

## REQ-100

- **TC-100** With Docling conversion and OCR in place, a picture with at least 15 words of recognised text in a mail is found by its words and comes back as the original.

## REQ-101

- **TC-101** An attachment item carries `role: attachment` and names the mailbox message, forwarded message or archive file it belongs to.

## REQ-102

- **TC-102** An attachment list entry has name, media type, size and id; the id is the parent id, `~`, and the hash of the disambiguated name; a missing item means the part stayed in the list.

## REQ-103

- **TC-103** A file or picture attachment item has no custom fields; its title is the manifest name; author, date, container, tags and privacy are copied as specified, and the forwarded subject is not copied onto the file.

## REQ-104

- **TC-104** An attachment item's version is the hash of its decoded bytes; the same version skips conversion; changed bytes are delivered again under the same id; a part with no item is retried on the next body read; a same-folder sync does not fetch the body; a flag change patches `fields.flags` without a body fetch, and only when the pond list differs, ignoring order; a restart uses that comparison; a part over 50 MB stays in the list; the original is the part's bytes and media type.

## REQ-105

- **TC-105** Attachment items are reconciled against their parent's current attachments; a disappeared attachment is deleted; a different version is a full delivery; a folder change that leaves the bytes the same leaves the attachment items in place, and a flag change patches `fields.flags` without moving those items.

## REQ-106

- **TC-106** Text attachments keep or become a cuttable text type; an empty text part stays listed; PDF and office parts are delivered only when Docling returns a document; pictures need 15 words; every other part stays listed and is not sent to Docling.

## REQ-107

- **TC-107** A forwarded message is an attachment item even with an empty body; its parent is the message that carried it; its text, title, author, date and custom fields come from the nested message; its attachments are its children; an unopened wrapper is not delivered and is not walked.

## REQ-108

- **TC-108** A zip or tar attachment, including a compressed tar, is an archive-file item whose text lists member paths; it copies the carrying message's author, date, container, tags and privacy; a delivered member's parent is the archive file; a lone `.gz`, 7z and rar are not opened.

## REQ-109

- **TC-109** An archive file is opened one level deep; a nested archive and a mail file inside it stay listed; member paths are names, and directories and links are omitted.

## REQ-110

- **TC-110** Archive members are typed by extension, including extensionless text without a NUL byte. Opening stops at 1000 file members or 200 MB. The declared size is not trusted: a member declared over the limit is listed and not read; a member inside the limit is read only up to one byte past it; bytes over the limit stay listed and are not delivered; the sum uses the greater of the declared size and the bytes read, including a tar size that disagrees with its header. For mail the member limit is 50 MB, and an archive file above 50 MB stays listed and is not opened. An unreadable archive file is still delivered with an empty listing.

## REQ-111

- **TC-111** A search filtered by kind `mail` returns messages, forwarded messages, archive files and other attachment items, with role and parent on each hit.

## REQ-112

- **TC-112** The Rinnsal submits one file to the async Docling file endpoint and sends the API key. Documents and pictures share one queue, so one file is in flight at a time. Another Rinnsal process may have its own call in flight. Remote services and callbacks stay disabled. The key is not logged and Hausteich never sees it. A folder image file is not sent.

## REQ-113

- **TC-113** A PDF or office conversion requests JSON, placeholder images, OCR with EasyOCR (`ocr_preset=easyocr`) for English, German, Spanish and Portuguese, the standard pipeline, heading levels and accurate tables; only `status: success` delivers `json_content`.

## REQ-114

- **TC-114** The Docling wait is 30 seconds per page, at least 1 minute and at most 20 minutes, counted from PDF pages, slides, stored Word pages or 500 spreadsheet rows, and the ceiling when the count cannot be read. PDF pages are not inspected for embedded images.

## REQ-115

- **TC-115** A standalone picture uses the async call with `to_formats=text` and the same OCR settings (EasyOCR, `en`, `de`, `es` and `pt`); the 15-word count is on that text; the Docling document is not stored; the budget is one page.

## REQ-116

- **TC-116** A text attachment, a converted PDF or office attachment, and a picture attachment with at least 15 words are found by their content, and the fetched original is that part.

## REQ-117

- **TC-117** A forwarded message is found by its own text, and an attachment inside it is found with the forwarded message as parent.

## REQ-118

- **TC-118** An archive file attached to a mail can be fetched as itself, and a log, PDF or picture one level inside it is found by the attachment rules.

## REQ-119

- **TC-119** `PATCH /v1/sources/{source}/items/{id}` applies the attributes it carries. An omitted attribute stays. `fields` merges one level. `text`, `format` or `title` rebuilds the chunks. `version`, `content_hash` or `fields` alone leaves the text and the chunks unchanged. An unknown item answers `404`. A body that is not a JSON object answers `422` and changes nothing. The call does not create an item.

## REQ-120

- **TC-120** `content_hash` is the lowercase hex SHA-256 of the original bytes. Hausteich stores it and returns it on the item list and in search hits. The copies read matches 64 hex characters ignoring letter case, and any other stored value is not a copies key. A patch that sets it leaves the text and the chunks unchanged. A PUT with the same version refreshes only the five mutable things and leaves a stored `content_hash` as stored, so a missing hash arrives by patch. A mail attachment and a folder file use the same value as their version. A mailbox message uses the SHA-256 of the raw message, patched on the next body read, and a flag change does not read the body. A paperless document uses `original_checksum` when it is 64 hex characters, and otherwise the SHA-256 of the upload, and the hash is not written back.

## REQ-121

- **TC-121** Each source keeps one long-poll open while an original is delivered. A task that arrives on that poll is queued, and the next long-poll is opened at once. A second idle poll is not registered. A fetch with no waiter answers `503` with `Retry-After` and an empty body. A busy database answers `503` with a JSON body. The two answers stay distinct.

## REQ-122

- **TC-122** `GET /v1/sources/{source}/items/{id}/copies` is an open read. It lists every item with the same `content_hash`, across sources, including the queried item: source, kind, id, title, locator and parent. The list is computed for the request and is not stored. An item with no `content_hash` returns only itself. The same report is found as a folder file on two computers, as a mail attachment whose parent is the message, and as a paperless document. The MCP adapter adds no tool for this read.

## REQ-123

- **TC-123** A folder archive file is an item even when it is larger than `max_file_bytes`. An original above 50 MB is still not passed through. Its text lists member paths and it carries `fields.attachments`. A delivered member's id is the archive path, `/`, and the member path. Its parent is the archive, its role is `attachment`, and its author, date, container, tags and privacy are copied from the archive. An image member and a member over `max_file_bytes` stay listed and are not delivered. Opening stops after 1000 file members or a summed 200 MB, using the shared opener with the folder member limit. An unreadable archive is delivered with an empty listing.

## REQ-124

- **TC-124** On the next sync the folder Rinnsal deletes items the current rules would not deliver, including a new blacklist entry, a new skip-name, a lower size limit, a removed root, and a file that is gone. Deleting an archive item removes its members. A removed root leaves its source registered until the owner revokes it, and the Rinnsal still deletes that source's items with the token it holds. Removing an exclusion delivers the file again. The file remains on disk.

## REQ-125

- **TC-125** The shared archive opener lists a member declared above the caller's limit and does not read it. It reads a member inside the limit only up to one byte past the limit, and lists without delivering it when the bytes read exceed the limit. The running sum counts the greater of the declared size and the bytes read. The member that would cross 1000 file members or 200 MB, and every later member, is left out. Zip and tar follow this rule, including a tar size that disagrees with its header. Page counting uses the same bounded read. Mail passes 50 MB. A folder archive passes the configured `max_file_bytes`.

## REQ-126

- **TC-126** The Docling client, the page counter, the archive opener, the fetch long-poll, content hashing and the comparison with the pond list are one shared library. The IMAP, folder and paperless-ngx Rinnsale call it and each keeps only the walk of its own sources.

## REQ-127

- **TC-127** The same report is found as a folder file on two computers, as a mail attachment, and as a paperless document, by the copies read. A folder that the config newly excludes disappears from the pond on the next sync, and the file remains on disk.

## REQ-128

- **TC-128** `GET /v1/tls-fingerprint` returns the SHA-256 fingerprint of the server certificate as JSON, `{"sha256": "…"}`, with the fingerprint in lowercase hex. The read needs no token. The admin UI shows the same fingerprint, in lowercase hex and in colon-separated hex, so the owner can configure the Rinnsale and the MCP adapter with it.

## REQ-129

- **TC-129** Each Rinnsal keeps its approved sources and their tokens in its state file. A missing state file means no stored state. The state file is written by writing a temporary file beside it and renaming it into place, so an interrupted write leaves the previous file. On Unix the file is owner-only (`0600`), and a directory the write creates for it is owner-only (`0700`). A directory that already exists keeps its permissions.

## REQ-130

- **TC-130** A correspondent, tag, storage path or document type can be renamed or deleted without the document's `modified` changing. A later sync compares the stored author, tags, container and document type with the names the archive lists now and delivers the document again when they differ, even though `modified` did not change. When `paperless.url` changes, the stored locators name the old URL. A later sync compares each stored locator with the locator for the configured URL and delivers the document again when they differ, so the stored locators name the configured URL. A correspondent, tag, storage path or document type that the archive answers `404` for has no name: the author or the container is empty, that tag is left out, or `fields.document_type` is absent. The document is still delivered, and the sync does not fail.

## REQ-131

- **TC-131** The admin UI has no login, so every admin `POST` (approving or denying a registration, revoking a Rinnsal or a source) passes one cross-site check before it changes anything. The check does not apply to `/` or to `/v1`. A request with `Sec-Fetch-Site: cross-site` is rejected. A request that carries `Origin` is accepted only when every `Origin` is `https://` followed by the host the request was sent to, compared without regard to case and ignoring a trailing slash; an `Origin` that is not text is rejected. A request without `Origin` is accepted only when its form body carries the `csrf_token` field with the token the server mints once at startup and puts into every admin form as a hidden field. A rejected admin `POST` answers `403` and changes nothing.
