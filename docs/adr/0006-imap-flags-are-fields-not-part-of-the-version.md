# IMAP flags are item fields, not part of the version

A mailbox message's version is its folder. IMAP flags, including `\Seen`, are stored in `fields.flags` and updated without a new version, so marking a message read does not download it again or replace its chunks.

## Considered options

- Folding every flag into the version. The pond then learns about `\Seen` only by replacing the whole item, which downloads the message and cuts it again.

## Consequences

- A flag change is a write of `fields.flags`. The stored text stays as it was.
- After a restart the Rinnsal has no remembered flags, so the next sync writes `fields.flags` for each message whose folder is unchanged. That write does not fetch the message body.
