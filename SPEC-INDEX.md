# Requirement index

The entry point for a ticket that cites a REQ or a TC: find the row, then read only that section. This table is generated from [SPEC-formal.md](SPEC-formal.md) by the section each `**REQ-n**` heading sits under, in file order; `scripts/spec-index.py --check` fails when the two disagree.

Requirements appended after the first pass (REQ-110 to REQ-131) sit inside the section they belong to, not at the end of the file.

How to read one requirement, and its test case:

```sh
sed -n '/^\*\*REQ-45\*\*/,/^\*\*/p' SPEC-formal.md
sed -n '/^## REQ-45$/,/^## REQ-46$/p' TESTSPEC.md
```

| Section | Requirements | Lines in SPEC-formal.md | Topic |
| --- | --- | --- | --- |
| §1. Goal of the first cut | REQ-1 to REQ-3 | 21-25 | The three Rinnsale |
| §3.1 Rinnsale, sources and tokens | REQ-4 to REQ-10, REQ-128 | 53-67 | Registration, approval, tokens |
| §3.2 Deliver an item | REQ-11 to REQ-15, REQ-120, REQ-16 to REQ-17, REQ-119, REQ-18 to REQ-22 | 73-122 | Attributes, external id, flags, patch, list; REQ-120 the content hash; REQ-119 the patch rule |
| §3.3 Remove an item | REQ-23 | 126 | Its children go with it |
| §3.4 What does the pond have? | REQ-24 | 130 | A source compares itself with the list |
| §3.5 Hand out an original | REQ-25 to REQ-26, REQ-121, REQ-27 to REQ-29 | 134-144 | The two 503 answers; REQ-121 the long-poll |
| §3.6 Writes and searches at the same time | REQ-30 to REQ-31 | 148-150 |  |
| §4. The Rinnsale | REQ-32, REQ-126, REQ-129 | 154-160 | A Rinnsal's job; REQ-126 the shared library |
| §4.1 IMAP | REQ-33 to REQ-40, REQ-101 to REQ-110, REQ-125, REQ-111 | 164-202 | Messages, attachments, flags; REQ-110 member types; REQ-125 the shared opener; REQ-111 the one `mail` kind |
| §4.2 Folders on a computer | REQ-41 to REQ-46, REQ-123 to REQ-124 | 206-220 | Roots, walk and exclusions, what is an item; REQ-123 folder archives; REQ-124 deleting what the rules no longer deliver |
| §4.3 paperless-ngx | REQ-47 to REQ-49, REQ-130 | 224-230 |  |
| §4.4 Docling conversion process | REQ-50 to REQ-52, REQ-112 to REQ-114, REQ-53 | 234-246 | The call, the wait budget, the shared queue |
| §4.5 Pictures | REQ-54 to REQ-57, REQ-115, REQ-58 | 250-260 | The 15-word rule; REQ-115 the OCR call |
| §5. Cutting and indexing | REQ-59 to REQ-63 | 264-272 |  |
| §6.1 Search | REQ-64 to REQ-67 | 297-303 | Open reads and the token rule |
| §6.2 Fetch an item | REQ-68 | 307 |  |
| §6.3 Fetch the original | REQ-69 to REQ-71 | 313-317 | The 50 MB ceiling |
| §6.4 MCP adapter | REQ-72 to REQ-75 | 321-327 | Three tools |
| §6.5 Copies | REQ-122 | 333 | The copies read |
| §7. Admin UI and dashboard | REQ-76 to REQ-79, REQ-131 | 337-352 |  |
| §8. Rules | REQ-80 to REQ-87 | 356-370 |  |
| §9. Done when | REQ-88 to REQ-100, REQ-127, REQ-116 to REQ-118 | 374-408 | First cut and the later Rinnsale; REQ-127 acceptance for copies across sources |

The line ranges are one satisfying answer to "read only that part"; when a requirement moves, the section heading wins and this row follows it in the same change. Follow the cross-references inside a requirement rather than assuming the section holds every rule it relies on.
