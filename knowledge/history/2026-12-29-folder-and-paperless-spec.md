---
type: Session
title: "Folder and paperless Rinnsale, content hash, and copies"
description: "Spec session that recorded the folder and paperless-ngx Rinnsale, a content hash, and an on-demand copies read, then split that work into milestone issues."
tags: [history, session, folders, paperless, spec]
generated: { by: agent/mcp, at: "2026-12-29T18:10:51Z" }
status: stable
---

Recorded 2026-12-29. The outline follows history/recording.

## Scope

The user asked to pull main and spec the remaining Rinnsale, folders and then paperless-ngx. The IMAP Rinnsal was already specified and implemented. The interview came first. The spec was written only after the user confirmed the agreement. Code, tests, and the README stayed as they were. After the spec was on main, the user asked for issues: first one spec issue, then that issue deleted and replaced by tracer-bullet tickets on the existing milestones, linked by blocked-by.

## Outcome

SPEC.md, SPEC-formal.md, TESTSPEC.md, and GLOSSARY.md describe both Rinnsale, the content hash, and the copies read. STACK.md was changed only where a row would have contradicted that. The words "later cut" were removed from those spec documents. The first-cut acceptance suite is still the IMAP Rinnsal only, and the same requirement ranges stay outside that suite. Commit `e5296c9` is on origin/main. No crate, test, or README change landed. Issue #90 was created and then deleted. Issues #91 through #97 are open.

## Decisions

1. A qualifying file is the item. Directories are containers. The version is the SHA-256 of the file bytes. Size and modification time decide whether the file is read again. The same bytes keep the version, so Docling is not called again. A rename or move deletes the old id and delivers the new one.
2. One folder process runs on each computer. The config names the computer. Each root is one source of kind file. The proposed source name is the computer name, a space, and the root name. Home may be a root. A root of `/`, or a parent of home, is refused, including when a symlink's target is one of those. The example blacklist, skip-names, and the 25000000 byte cap are config, not code. A missing config file, or a missing required key, keeps the process from starting.
3. Symlinks are followed and may leave the root. The id is the path the walk saw. Size and modification time come from the target. A cycle is walked once. Dot components, the directory blacklist, the file skip-names, devices, sockets, and fifos are skipped, including on the target.
4. The locator is the computer name, `://`, and the walked path, as in `laptop://docs/report.pdf`. The resolved path is not stored. An original fetch walks the id from the root under the current rules and does not open the locator as a filesystem path.
5. Text types match mail members. A PDF or office file goes through the same Docling call as mail and is that file's item. A folder image file is not an item and is not sent to Docling or OCR. A mail picture, including a picture member of a mail archive file, still uses the 15-word rule. An empty file, an unknown type, and a loose file over the configured size are not delivered.
6. A folder archive file is an item even when it is larger than the file cap. It uses the shared opener one level deep. Members are classified as loose folder files, not by the mail 15-word rule. A delivered member's id is the archive path, `/`, and the member path. An image member and a member over the file cap stay listed and are not delivered. Opening stops after 1000 file members or a summed 200 MB. The declared size is not trusted. Hausteich still refuses to pass through an original above 50 MB.
7. Narrowing the config deletes already-delivered items on the next sync. The file stays on disk. A removed root leaves its source registered until the owner revokes it, and the Rinnsal still deletes that source's items with the token it holds. Removing an exclusion delivers the file again. There is no glob syntax beyond the two lists.
8. Copies are not a stored field. `GET` of the item's copies path is an open read, computed from the content hash, across mail, folders, and paperless, including the item that was asked about. An item with no hash returns only itself. Nothing is deduplicated. The MCP adapter stays at three tools.
9. The content hash is the lowercase hex SHA-256 of the original bytes, stored as a common attribute. A patch that sets it leaves the text and the chunks unchanged. A same-version PUT does nothing, so a missing hash arrives by patch. A mail attachment's hash equals its version. A mailbox message's hash is the raw message, patched on the next body read. A flag change does not read the body. A paperless document uses `original_checksum` when that value is 64 hex characters, and otherwise the SHA-256 of the upload. The hash is not written back into the archive.
10. The paperless-ngx Rinnsal is its own process beside the archive, not a plugin. One source of kind document, token, read-only. One item per document id, latest file version, version is `modified`. Trash is skipped. Leaving the visible list deletes the pond item. Restore delivers it again. The text is the extracted content, including when empty. The original is the upload (`original=true`), not the generated archive PDF. Custom fields stay in the archive. It does not call Docling and does not open archive files.
11. The Docling client, the page counter, the archive opener, the fetch long-poll, content hashing, and the pond comparison are one shared library. Each Rinnsal keeps only the walk of its own sources. One file is in flight to Docling per process. The page budget and the page estimates are the ones already used for mail. The long-poll keeps one waiter across delivery, queues a task that arrives on that poll, and refuses a second idle poll. An empty-body 503 and a JSON busy 503 stay distinct.
12. The label "later cut" was removed from the spec documents. The first-cut acceptance boundary stayed: the assembled suite exercises the IMAP Rinnsal only.

## Artifacts

- Pull of main, fast-forward `c019665` to `30a7193` (fix(imap): cap the bytes read from tar members and other attachments, #88).
- `e5296c9` docs: specify the folder and paperless Rinnsale. Pushed to origin/main. `git rev-list --count origin/main..HEAD` printed 0.
- Documents in that commit: SPEC.md, SPEC-formal.md, TESTSPEC.md, GLOSSARY.md, STACK.md.
- Requirements rewritten in place: REQ-41 through REQ-49, and the mail, Docling, picture, list, search, and acceptance requirements that the new rules touch. Added REQ-120 through REQ-127. Cases TC-1 and TC-41 through TC-49, plus the new cases TC-120 through TC-127. TC-121 is inside the first-cut suite. The others in that new range are not.
- Issue #90, Deliver folder files and paperless documents, and show copies of the same bytes. Created by `/to-spec`, then deleted at the user's request.
- Issue #91, Share the Docling client, archive opener, and fetch long-poll across Rinnsale. Milestone Email (IMAP). No blockers.
- Issue #92, Store a content hash on each mail item. Milestone Email (IMAP). No blockers.
- Issue #93, List the other items that carry the same original bytes. Milestone Email (IMAP). Blocked by #92.
- Issue #94, Deliver a file from a folder root and hand out its original. Milestone Folders. Blocked by #91 and #92.
- Issue #95, Open a folder archive one level and deliver its members. Milestone Folders. Blocked by #94.
- Issue #96, Remove folder items the config no longer allows. Milestone Folders. Blocked by #94.
- Issue #97, Deliver a paperless-ngx document and hand out the uploaded file. Milestone paperless-ngx. Blocked by #91 and #92.
- Each of #91 through #97 is labelled enhancement and ready-for-development.

## User corrections

- Symlinks are followed, and they may leave the root.
- The credential names and the 25 MB cap are a default config, not magic in the code. A blacklist of directory names excludes trees such as GitHub.
- Images are not sent to Docling. They are assumed to be photos. Archive files are exempt from the 25 MB rule and are opened one level.
- Copies are calculated on demand, not persisted. The same request should find the file on two machines, the mail attachment, and the paperless document.
- A new exclusion removes previously delivered items from the pond. The paperless Rinnsal does not write a hash back into the archive.
- The locator's computer part has to look different from the path, as in `laptop://`.
- "make sure we have common standards across all Rinnsale", including the async one-at-a-time Docling call, the page budget, the long-poll, and declared size versus bytes actually read. Shared code where that is reasonable.
- "remove the \"later cut\" wording", then commit and push, then `/to-spec`.
- "why just one issue? Yesterday you created a couple for some of the work on IMAP." Then: "my bad; delete the issue you just created and then run `/to-tickets`" and link the issues to the milestones and to each other. The user later said the to-spec versus to-tickets question was their error.

## Process observations

- The spec write was split by a context compaction. The resumed pass re-read the exact REQ-110 line after one replacement failed because the searched text did not match the file.
- `/to-spec` published one issue that held every decision from the conversation. Yesterday's first `/to-spec` pass published only the flags change as #62, and the user then had the attachment, Docling, and picture work published as #63, #64, and #65. The comparison is what the user asked about. The follow-up was `/to-tickets`, not a second `/to-spec`.
- `/to-tickets` says to show the breakdown and wait for approval. The same message that named the skill also said to create the issues, so #91 through #97 were published without that quiz.
- `/to-spec` says to check the test seam before publishing. #90 stated one seam, a Rinnsal as Hausteich observes it, and was deleted before the user commented on the seam.
- GitHub accepted the deletion of #90. Blocked-by links were posted with each blocker's numeric issue id as an integer.
- The content hash and the copies read were placed on the Email (IMAP) milestone. There is no separate milestone for the pond. Folders and paperless-ngx already had milestones, and the new Rinnsal issues use those.
- Removing the words "later cut" left the exclusion list in the test-spec header. TC-65, TC-67, and TC-119, which stay inside the first-cut suite, were also rewritten to require the content hash and the copies read.

## Left for later

- Implement #91 and #92 first. #93, #94, and #97 wait on those. #95 and #96 wait on #94.
- The README still describes the implemented IMAP Rinnsal. It was not rewritten for folders or paperless-ngx.
- The retro is filed and unadopted.
- Review accumulated session notes before changing processes or guidelines.

# Related Concepts
- [How session history is recorded](recording.md): Outline this session note follows.
- [IMAP attachments, flags, patch, and list](2026-12-28-imap-spec.md): IMAP spec session this one continues from. Mail attachment, Docling, and picture rules stayed, and the folder picture rule changed.
- [Attachment path, pond item, Docling classification, and the long-poll waiter](2026-12-28-imap-architecture-review.md): Yesterday's long-poll and declared-versus-actual rules, kept as shared behavior.
- [Retro of the folder and paperless spec session](../retros/2026-12-29-folder-and-paperless-spec.md): Unadopted environment candidates from this session.
