# Requirement index

The entry point for a ticket that cites a REQ or a TC: find the section, then read only that section. The numbering is sequential by section except where later work was appended out of order: REQ-110 to REQ-127 sit in the section they belong to, though their numbers follow §9's. The section heading in [SPEC-formal.md](SPEC-formal.md) is the authority; this table is the map.

How to read one requirement without the file whole:

- `sed -n '/^\*\*REQ-45\*\*/,/^\*\*/p' SPEC-formal.md`
- `sed -n '/^## REQ-45$/,/^## REQ-46$/p' TESTSPEC.md`

| Section | Requirements | Topic |
| --- | --- | --- |
| §1 | REQ-1 to REQ-3 | Goal of the first cut; the three Rinnsale |
| §3.1 | REQ-4 to REQ-10 | Rinnsale, sources, tokens, registration and approval |
| §3.2 | REQ-11 to REQ-22 | Deliver an item: attributes, external id, custom fields, flags, patch, list |
| §3.3 | REQ-23 | Remove an item; its children go with it |
| §3.4 | REQ-24 | What does the pond have; a source compares itself with the list |
| §3.5 | REQ-25 to REQ-29, REQ-121 | Hand out an original; the two different 503 answers; the one long-poll per source |
| §3.6 | REQ-30 to REQ-31 | Writes and searches at the same time |
| §4, introduction | REQ-32 | A Rinnsal's job: compare, deliver, remove, stay connected |
| §4.1 | REQ-33 to REQ-40, REQ-100 to REQ-111 | IMAP Rinnsal: messages, attachments, forwarded messages, flags; REQ-104 the version rule, REQ-110 member types, REQ-111 the one `mail` kind |
| §4.2 | REQ-41 to REQ-46, REQ-120, REQ-123, REQ-124 | Folders Rinnsal: roots, walk and exclusion rules, what is an item, unreadable files; the content hash; folder archives; deleting what the rules no longer deliver |
| §4.3 | REQ-47 to REQ-49 | paperless-ngx Rinnsal |
| §4.4 | REQ-50 to REQ-53, REQ-112 to REQ-114 | Docling conversion process: the call, the wait budget, the shared queue |
| §4.5 | REQ-54 to REQ-58, REQ-115 | Pictures and OCR; the 15-word rule |
| §5 | REQ-59 to REQ-63 | Cutting and indexing |
| §6.1 | REQ-64 to REQ-67 | Search; open reads and the token rule |
| §6.2 | REQ-68 | Fetch an item |
| §6.3 | REQ-69 to REQ-71 | Fetch the original; the 50 MB ceiling |
| §6.4 | REQ-72 to REQ-75 | MCP adapter; three tools |
| §6.5 | REQ-122 | Copies of the same bytes |
| §7 | REQ-76 to REQ-79 | Admin UI and dashboard |
| §8 | REQ-80 to REQ-87 | Rules |
| §9 | REQ-88 to REQ-109, REQ-116 to REQ-118, REQ-127 | Done when: the first cut, the later Rinnsale, and their acceptance |
| §4, introduction | REQ-126 | The shared Rinnsal library |

Adjacent requirements are commonly cross-referenced (REQ-43 cites REQ-124, REQ-49 cites REQ-120); follow the citation rather than assuming the section holds every rule the requirement relies on. Update the row when a requirement moves section.
