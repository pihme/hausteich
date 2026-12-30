#!/usr/bin/env python3
"""Write SPEC-INDEX.md from SPEC-formal.md, or check that the two agree.

The index lists, per section, which requirements sit under it. A requirement
appended after the first pass sits inside the section it belongs to, not at the
end of the file, so the index is generated from the heading each **REQ-n** line
sits under rather than typed by hand.

    scripts/spec-index.py            # rewrite SPEC-INDEX.md
    scripts/spec-index.py --check    # exit 1 when the file disagrees with the spec

The topic column is prose, kept in TOPICS below. A section the script has not
seen is listed with an empty topic and named in the output, rather than given an
invented one.
"""
import pathlib
import re
import sys

# Headings in SPEC-formal.md exactly as written, without "## " or "### ".
TOPICS = {
    "1. Goal of the first cut": "The three Rinnsale",
    "3.1 Rinnsale, sources and tokens": "Registration, approval, tokens",
    "3.2 Deliver an item": "Attributes, external id, flags, patch, list; REQ-120 the content hash; REQ-119 the patch rule",
    "3.3 Remove an item": "Its children go with it",
    "3.4 What does the pond have?": "A source compares itself with the list",
    "3.5 Hand out an original": "The two 503 answers; REQ-121 the long-poll",
    "3.6 Writes and searches at the same time": "",
    "4. The Rinnsale": "A Rinnsal's job; REQ-126 the shared library",
    "4.1 IMAP": "Messages, attachments, flags; REQ-110 member types; REQ-125 the shared opener; REQ-111 the one `mail` kind",
    "4.2 Folders on a computer": "Roots, walk and exclusions, what is an item; REQ-123 folder archives; REQ-124 deleting what the rules no longer deliver",
    "4.3 paperless-ngx": "",
    "4.4 Docling conversion process": "The call, the wait budget, the shared queue",
    "4.5 Pictures": "The 15-word rule; REQ-115 the OCR call",
    "5. Cutting and indexing": "",
    "6.1 Search": "Open reads and the token rule",
    "6.2 Fetch an item": "",
    "6.3 Fetch the original": "The 50 MB ceiling",
    "6.4 MCP adapter": "Three tools",
    "6.5 Copies": "The copies read",
    "7. Admin UI and dashboard": "",
    "8. Rules": "",
    "9. Done when": "First cut and the later Rinnsale; REQ-127 acceptance for copies across sources",
}

HEADER = """# Requirement index

The entry point for a ticket that cites a REQ or a TC: find the row, then read only that section. This table is generated from [SPEC-formal.md](SPEC-formal.md) by the section each `**REQ-n**` heading sits under, in file order; `scripts/spec-index.py --check` fails when the two disagree.

Requirements appended after the first pass (REQ-110 to REQ-131) sit inside the section they belong to, not at the end of the file.

How to read one requirement, and its test case:

```sh
sed -n '/^\\*\\*REQ-45\\*\\*/,/^\\*\\*/p' SPEC-formal.md
sed -n '/^## REQ-45$/,/^## REQ-46$/p' TESTSPEC.md
```

| Section | Requirements | Lines in SPEC-formal.md | Topic |
| --- | --- | --- | --- |
"""

FOOTER = """
The line ranges are one satisfying answer to "read only that part"; when a requirement moves, the section heading wins and this row follows it in the same change. Follow the cross-references inside a requirement rather than assuming the section holds every rule it relies on.
"""


def sections(spec_text):
    """Ordered sections: [title, [REQ numbers], first line, last line]."""
    out = []
    section = None
    subsection = None
    for number, line in enumerate(spec_text.split("\n"), 1):
        if line.startswith("## "):
            section, subsection = line[3:].strip(), None
        elif line.startswith("### "):
            subsection = line[4:].strip()
        match = re.match(r"\*\*REQ-(\d+)\*\*", line)
        if match:
            req = int(match.group(1))
            title = subsection or section
            if out and out[-1][0] == title:
                out[-1][1].append(req)
                out[-1][3] = number
            else:
                out.append([title, [req], number, number])
    return out


def ranges(numbers):
    out = []
    for req in numbers:
        if out and out[-1][1] == req - 1:
            out[-1][1] = req
        else:
            out.append([req, req])
    return ", ".join(f"REQ-{a}" if a == b else f"REQ-{a} to REQ-{b}" for a, b in out)


def render(spec_text):
    rows = []
    unknown = []
    for title, reqs, first, last in sections(spec_text):
        topic = TOPICS.get(title)
        if topic is None:
            topic = ""
            unknown.append(title)
        span = str(first) if first == last else f"{first}-{last}"
        rows.append(f"| §{title} | {ranges(reqs)} | {span} | {topic} |")
    return HEADER + "\n".join(rows) + "\n" + FOOTER, unknown


def main(argv):
    root = pathlib.Path(__file__).resolve().parent.parent
    wanted, unknown = render((root / "SPEC-formal.md").read_text())
    index_path = root / "SPEC-INDEX.md"
    if "--check" in argv:
        current = index_path.read_text() if index_path.exists() else ""
        if current != wanted:
            print("SPEC-INDEX.md disagrees with SPEC-formal.md; run scripts/spec-index.py")
            return 1
        print("SPEC-INDEX.md matches SPEC-formal.md")
        return 0
    index_path.write_text(wanted)
    if unknown:
        print("Sections with no topic yet: " + "; ".join(unknown))
    print(f"wrote {index_path}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
