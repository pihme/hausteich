# Hausteich test specification

Status: version 1 draft. The cases in this file are the planned acceptance tests. Cases carry stable IDs (`TC-n`). Tests cite these IDs in the test name or a comment. A test may cite more than one case. New cases get the next free number. Removed numbers are not reused.

Each case checks the requirement in its heading. Headings follow [SPEC-formal.md](SPEC-formal.md). Terms are in [GLOSSARY.md](GLOSSARY.md). This file does not add requirements. The case IDs are TC-1 through TC-119.

Cases for later-cut requirements (`REQ-37` through `REQ-58`, `REQ-99` through `REQ-100`, and `REQ-101` through `REQ-118`) are reserved for those cuts and are not part of the first-cut acceptance.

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

- **TC-1** The first-cut acceptance suite exercises the IMAP Rinnsal only; folders and paperless-ngx are documented as later cuts and have no active first-cut tests.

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

- **TC-17** Re-delivery with the same version returns `200` and changes nothing; a new id returns `201`; a known id with a new version replaces the text, all common and custom fields, and chunks and returns `200`.

## REQ-18

- **TC-18** A delivery or a patch returns only after the item is searchable; no queue delays it.

## REQ-19

- **TC-19** `privacy` accepts `default` and `sensitive`; `default` is used when omitted; the value is returned with the item and in search hits and is not interpreted.

## REQ-20

- **TC-20** Hausteich receives text and never receives a PDF or office file; the Rinnsal decodes MIME and reads the source.

## REQ-21

- **TC-21** The IMAP Rinnsal lists all attachments in `fields.attachments`; a supported attachment is delivered as a child item only when the Docling and OCR processes exist and the relevance rules pass; skipped and unsupported attachments stay in the manifest.

## REQ-22

- **TC-22** No picture data is stored in the pond.

## REQ-23

- **TC-23** Deleting an item removes it and its chunks; deleting an unknown id returns `204`; deleting a parent removes every descendant that names it through `parent`, to any depth.

## REQ-24

- **TC-24** The item list returns one source's items in id order with `after` and `limit`, page by page. Each entry carries the stored attributes except `text` and `format`. Reading one item still returns the text and the format.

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

- **TC-36** The parts `mail-parser` lists as attachments, and not the chosen body, are listed in `fields.attachments` with name, media type and size. The first cut delivers no attachment items.

## REQ-37

- **TC-37** A PDF or office attachment is delivered as an item when Docling conversion succeeds; a text attachment is delivered in a format Hausteich cuts. (Later cut.)

## REQ-38

- **TC-38** A picture attachment is delivered only when OCR recognises at least 15 words. (Later cut.)

## REQ-39

- **TC-39** An unsupported attachment stays in `fields.attachments` only and is not sent to Docling. (Later cut.)

## REQ-40

- **TC-40** A picture the message only links to is never loaded. (Later cut.)

## REQ-41

- **TC-41** The folder Rinnsal runs on each listed computer and uses one source per folder tree. (Later cut.)

## REQ-42

- **TC-42** The folder Rinnsal reads only listed folders, skips hidden files and skips files that look like keys or credentials. (Later cut.)

## REQ-43

- **TC-43** A folder item id is the path below the listed folder; version comes from size and modification time or a hash; a moved file is removed and added. (Later cut.)

## REQ-44

- **TC-44** Folder text files are delivered as they are with file name, directory and computer path fields. (Later cut.)

## REQ-45

- **TC-45** Folder PDF and office files go through Docling conversion and are delivered as Docling documents. (Later cut.)

## REQ-46

- **TC-46** Folder picture files go through the picture path. (Later cut.)

## REQ-47

- **TC-47** The paperless-ngx Rinnsal uses one source, reads through the archive API and never changes a document. (Later cut.)

## REQ-48

- **TC-48** A paperless-ngx item id is the archive document id and its version is the document modification time. (Later cut.)

## REQ-49

- **TC-49** paperless-ngx items carry the archive text, title, correspondent, date, tags and archive address. (Later cut.)

## REQ-50

- **TC-50** Docling conversion runs in a separate process pinned to docling-serve v1.43.0; the search core accepts any DoclingDocument, records its schema version and warns on an unknown version. (Later cut.)

## REQ-51

- **TC-51** A Rinnsal sends PDF or office files to Docling conversion and delivers the result with the Docling format; text files pass through; pictures go to OCR. (Later cut.)

## REQ-52

- **TC-52** If Docling conversion is unreachable, returns an error, or exceeds its budget, the part stays in the list and is tried again the next time the message body is read and the part has no item yet. (Later cut.)

## REQ-53

- **TC-53** paperless-ngx documents do not go through Docling conversion. (Later cut.)

## REQ-54

- **TC-54** No picture data reaches the pond; the Rinnsal removes pictures from Docling documents and Docling conversion may also drop pictures found in a PDF. (Later cut.)

## REQ-55

- **TC-55** OCR runs in a separate process using the docling-serve call with `to_formats=text` and the same OCR settings as document conversion. (Later cut.)

## REQ-56

- **TC-56** OCR text in a picture inside a document is part of the document text; the document original with pictures is fetched through the Rinnsal. (Later cut.)

## REQ-57

- **TC-57** A standalone picture becomes an item when OCR recognises at least 15 words, with the item it belongs to as `parent` and the picture as original; below the threshold, or on an OCR error, it is not delivered. (Later cut.)

## REQ-58

- **TC-58** A Rinnsal uses only pictures the message or file contains and never loads a linked picture. (Later cut.)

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

- **TC-65** Search returns one hit per item with up to three best passages, item score equal to best chunk score, no thread grouping, and all item metadata fields; Hausteich uses the grouped document-level surface.

## REQ-66

- **TC-66** Search works without a language model.

## REQ-67

- **TC-67** Search, get item and get original are readable without an application token on the home network; writes require a source token.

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

- **TC-88** The first cut is the IMAP Rinnsal with message bodies; later Rinnsale use the same interface without changing it; attachments are not part of first-cut acceptance.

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

- **TC-98** Each later Rinnsal follows the same acceptance points in the order of section 4. (Later cut.)

## REQ-99

- **TC-99** With Docling conversion and OCR in place, a PDF or office file in a listed folder is found by its content and no picture data is in the pond. (Later cut.)

## REQ-100

- **TC-100** With Docling conversion and OCR in place, a picture with at least 15 words of recognised text in a folder or mail is found by its words and comes back as the original. (Later cut.)

## REQ-101

- **TC-101** An attachment item carries `role: attachment` and names the mailbox message, forwarded message or archive file it belongs to. (Later cut.)

## REQ-102

- **TC-102** An attachment list entry has name, media type, size and id; the id is the parent id, `~`, and the hash of the disambiguated name; a missing item means the part stayed in the list. (Later cut.)

## REQ-103

- **TC-103** A file or picture attachment item has no custom fields; its title is the manifest name; author, date, container, tags and privacy are copied as specified, and the forwarded subject is not copied onto the file. (Later cut.)

## REQ-104

- **TC-104** An attachment item's version is the hash of its decoded bytes; the same version skips conversion; changed bytes are delivered again under the same id; a part with no item is retried on the next body read; a same-folder sync does not fetch the body; a flag change patches `fields.flags` without a body fetch, and only when the pond list differs, ignoring order; a restart uses that comparison; a part over 50 MB stays in the list; the original is the part's bytes and media type. (Later cut.)

## REQ-105

- **TC-105** Attachment items are reconciled against their parent's current attachments; a disappeared attachment is deleted; a different version is a full delivery; a folder change that leaves the bytes the same leaves the attachment items in place, and a flag change patches `fields.flags` without moving those items. (Later cut.)

## REQ-106

- **TC-106** Text attachments keep or become a cuttable text type; an empty text part stays listed; PDF and office parts are delivered only when Docling returns a document; pictures need 15 words; every other part stays listed and is not sent to Docling. (Later cut.)

## REQ-107

- **TC-107** A forwarded message is an attachment item even with an empty body; its parent is the message that carried it; its text, title, author, date and custom fields come from the nested message; its attachments are its children; an unopened wrapper is not delivered and is not walked. (Later cut.)

## REQ-108

- **TC-108** A zip or tar attachment, including a compressed tar, is an archive-file item whose text lists member paths; it copies the carrying message's author, date, container, tags and privacy; a delivered member's parent is the archive file; a lone `.gz`, 7z and rar are not opened. (Later cut.)

## REQ-109

- **TC-109** An archive file is opened one level deep; a nested archive and a mail file inside it stay listed; member paths are names, and directories and links are omitted. (Later cut.)

## REQ-110

- **TC-110** Archive members are typed by extension, including extensionless text without a NUL byte; opening stops at 1000 file members or 200 MB; a part over 50 MB stays listed and is not opened; an unreadable archive file is still delivered with an empty listing. (Later cut.)

## REQ-111

- **TC-111** A search filtered by kind `mail` returns messages, forwarded messages, archive files and other attachment items, with role and parent on each hit. (Later cut.)

## REQ-112

- **TC-112** The Rinnsal submits one file to the async Docling file endpoint and sends the API key; remote services and callbacks stay disabled; the key is not logged and Hausteich never sees it. (Later cut.)

## REQ-113

- **TC-113** A PDF or office conversion requests JSON, placeholder images, OCR with EasyOCR (`ocr_preset=easyocr`) for English, German, Spanish and Portuguese, the standard pipeline, heading levels and accurate tables; only `status: success` delivers `json_content`. (Later cut.)

## REQ-114

- **TC-114** The Docling wait is 30 seconds per page, at least 1 minute and at most 20 minutes, counted from PDF pages, slides, stored Word pages or 500 spreadsheet rows, and the ceiling when the count cannot be read. PDF pages are not inspected for embedded images. (Later cut.)

## REQ-115

- **TC-115** A standalone picture uses the async call with `to_formats=text` and the same OCR settings (EasyOCR, `en`, `de`, `es` and `pt`); the 15-word count is on that text; the Docling document is not stored; the budget is one page. (Later cut.)

## REQ-116

- **TC-116** A text attachment, a converted PDF or office attachment, and a picture attachment with at least 15 words are found by their content, and the fetched original is that part. (Later cut.)

## REQ-117

- **TC-117** A forwarded message is found by its own text, and an attachment inside it is found with the forwarded message as parent. (Later cut.)

## REQ-118

- **TC-118** An archive file attached to a mail can be fetched as itself, and a log, PDF or picture one level inside it is found by the attachment rules. (Later cut.)

## REQ-119

- **TC-119** `PATCH /v1/sources/{source}/items/{id}` applies the attributes it carries. An omitted attribute stays. `fields` merges one level. `text`, `format` or `title` rebuilds the chunks. `version` or `fields` alone leaves the text and the chunks unchanged. An unknown item answers `404`. A body that is not a JSON object answers `422` and changes nothing. The call does not create an item.
