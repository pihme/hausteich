# Attachment items form a tree

A mailbox message lists its own attachments. A forwarded message and an archive file are attachment items, and the files inside them are their children, so opening the mail, the forward or the tarball is fetching that item, and searching a log or a PDF inside it finds the child.

## Considered options

- Every extracted file names the mailbox message as parent. That makes a PDF inside a forward look like the owner attached it, and it leaves no item to open for the forward or the tarball.

## Consequences

- Removing a mailbox message removes the forwarded message, the archive file and their members, because delete already follows `parent` to any depth.
