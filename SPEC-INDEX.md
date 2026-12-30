# Requirement index

The entry point for a ticket that cites a REQ or a TC: find the row, then read only that section. This table is generated from [SPEC-formal.md](SPEC-formal.md) by the section each `**REQ-n**` heading sits under, in file order. Requirements appended after the first pass (REQ-110 to REQ-127) sit inside the section they belong to, not at the end of the file.

How to read one requirement, and its test case:

```sh
sed -n '/^\*\*REQ-45\*\*/,/^\*\*/p' SPEC-formal.md
sed -n '/^## REQ-45$/,/^## REQ-46$/p' TESTSPEC.md
```

| Section | Requirements | Lines in SPEC-formal.md | Topic |
| --- | --- | --- | --- |
| §1 Goal of the first cut | REQ-1 to REQ-3 | 21-25 | The three Rinnsale |
| §3.1 Rinnsale, sources and tokens | REQ-4 to REQ-10 | 53-65 | Registration, approval, tokens |
| §3.2 Deliver an item | REQ-11 to REQ-15, REQ-120, REQ-16 to REQ-17, REQ-119, REQ-18 to REQ-22 | 71-120 | Attributes, external id, flags, patch, list; REQ-120 the content hash; REQ-119 the patch rule |
| §3.3 Remove an item | REQ-23 | 124 | Its children go with it |
| §3.4 What does the pond have? | REQ-24 | 128 | A source compares itself with the list |
| §3.5 Hand out an original | REQ-25 to REQ-26, REQ-121, REQ-27 to REQ-29 | 132-142 | The two 503 answers; REQ-121 the long-poll |
| §3.6 Writes and searches at the same time | REQ-30 to REQ-31 | 146-148 | |
| §4 The Rinnsale (introduction) | REQ-32, REQ-126 | 152-156 | A Rinnsal's job; REQ-126 the shared library |
| §4.1 IMAP | REQ-33 to REQ-40, REQ-101 to REQ-110, REQ-125, REQ-111 | 160-198 | Messages, attachments, flags; REQ-110 member types; REQ-125 the shared opener; REQ-111 the one `mail` kind |
| §4.2 Folders on a computer | REQ-41 to REQ-46, REQ-123 to REQ-124 | 202-216 | Roots, walk and exclusions, what is an item; REQ-123 folder archives; REQ-124 deleting what the rules no longer deliver |
| §4.3 paperless-ngx | REQ-47 to REQ-49 | 220-224 | |
| §4.4 Docling conversion process | REQ-50 to REQ-52, REQ-112 to REQ-114, REQ-53 | 228-240 | The call, the wait budget, the shared queue |
| §4.5 Pictures | REQ-54 to REQ-57, REQ-115, REQ-58 | 244-254 | The 15-word rule; REQ-115 the OCR call |
| §5 Cutting and indexing | REQ-59 to REQ-63 | 258-266 | |
| §6.1 Search | REQ-64 to REQ-67 | 291-297 | Open reads and the token rule |
| §6.2 Fetch an item | REQ-68 | 301 | |
| §6.3 Fetch the original | REQ-69 to REQ-71 | 307-311 | The 50 MB ceiling |
| §6.4 MCP adapter | REQ-72 to REQ-75 | 315-321 | Three tools |
| §6.5 Copies | REQ-122 | 327 | The copies read |
| §7 Admin UI and dashboard | REQ-76 to REQ-79 | 331-344 | |
| §8 Rules | REQ-80 to REQ-87 | 348-362 | |
| §9 Done when | REQ-88 to REQ-100, REQ-127, REQ-116 to REQ-118 | 366-400 | First cut and the later Rinnsale; REQ-127 acceptance for copies across sources |

Every requirement from REQ-1 to REQ-127 appears exactly once in the table. The line ranges are a convenience; when a requirement moves, the section heading wins and this row follows it in the same change. Follow the cross-references inside a requirement (REQ-43 cites REQ-120, REQ-127 cites REQ-124) rather than assuming the section holds every rule it relies on.
