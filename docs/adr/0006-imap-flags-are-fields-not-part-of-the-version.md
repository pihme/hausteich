# IMAP flags are item fields, not part of the version

A mailbox message's version is its folder. IMAP flags, including `\Seen`, are stored in `fields.flags` and updated without a new version, so marking a message read does not download it again or replace its chunks.

## Considered options

- Folding every flag into the version. The pond then learns about `\Seen` only by replacing the whole item, which downloads the message and cuts it again.
- A route that writes only flags. The pond would then know one custom field of one Rinnsal by name.
- Writing `fields.flags` for every message after a restart. The item list already carries the stored flags, so the Rinnsal can compare and patch the ones that differ.

## Consequences

- A flag change is a patch of `fields.flags` on the item. The stored text stays as it was. The same patch can carry any other attribute of an item, including `version` on its own. `text`, `format` and `title` are the attributes that rebuild the chunks.
- The Rinnsal compares the mailbox with the source's item list. That list carries every stored attribute except `text` and `format`. It patches `fields.flags` only when the flags differ, ignoring order. A restart uses that same comparison.
- The address tree keeps the folder, the UID and the UIDVALIDITY for the original fetch. It does not keep flags.
