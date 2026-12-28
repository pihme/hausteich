# Docling waits by page count

Docling is called one file at a time on the async file endpoint. The wait is 30 seconds per page, at least one minute and at most 20 minutes. The count comes from the PDF page tree, from slides, from the page count stored in a word-processing file, or from used rows in a spreadsheet, not from the file size.

## Considered options

- A fixed 10 or 15 minute timeout. A normal attachment finishes in seconds on the published CPU numbers, and a fully scanned attachment needs longer than a short one. File size is a poor stand-in, because a few hundred kilobytes can be many text pages or one scanned page.

## Consequences

- One slow conversion holds up the other attachments in that run. The rest of the mailbox is delivered on the next run.
