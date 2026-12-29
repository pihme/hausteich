# Hausteich

A private store for one household's own data, filled by helpers and queried by applications.

## Language

**Hausteich**:
The pond: the passive store that receives items, indexes their text and answers queries.

**Source**:
One place where data lives, registered in Hausteich under a name: one mailbox, one folder tree or one archive.

**Item**:
One thing from a source: a message, a file or a document, identified by its **Source** and **External id**.

**External id**:
The id a **Rinnsal** makes up for an **Item**. Hausteich stores it and never interprets it.

**Locator**:
A URL or path a **Rinnsal** stores with an **Item** to find the **Original** again. Hausteich stores it and never follows it.

**Original**:
The **Item** as it is at the source. Hausteich holds only the text it was handed.

**Content hash**:
The SHA-256 of an **Item**'s **Original** bytes. Items that share it are the same bytes.
_Avoid_: checksum

**Chunk**:
A passage of an **Item**, the unit that is embedded, indexed and returned as a hit.

**Rinnsal**:
A long-running helper process that draws from one or more **Sources** and fills Hausteich.

**Registration**:
A **Rinnsal**'s request to be approved by the owner before it can write to Hausteich.

**Registration secret**:
The secret a **Rinnsal** uses to poll its pending **Registration**.

**Source token**:
The credential a **Rinnsal** uses to write to one **Source**.

**Privacy level**:
A label on an **Item**, with the first values `default` and `sensitive`. Nothing acts on it yet.

**Title context**:
The **Item**'s title carried as the outermost heading-path entry of every **Chunk**.

**Custom fields**:
Fields specific to a **Rinnsal** kind, stored in an **Item**'s `fields` object. Hausteich stores and returns them without interpreting them.

**Attachment**:
A part listed on an **Item**: a name, a media type, a size and the **External id** an **Attachment item** would have.
_Avoid_: file

**Attachment item**:
An **Item** delivered for an **Attachment**. It has role `attachment` and a parent **Item**.
_Avoid_: child

**Forwarded message**:
An **Attachment item** whose **Original** is a nested mail. Its parent is the message that carried it, and its attachments are its children.

**Archive file**:
A zip or tar opened one level and delivered as an **Item**: a mail **Attachment item**, or a file from a folder.
_Avoid_: archive

**Docling conversion process**:
A separate process that turns a PDF or office file into a Docling document for a **Rinnsal**.

**OCR process**:
A separate process that reads text from a picture for a **Rinnsal** or the **Docling conversion process**.

**Admin UI**:
The owner-facing web interface for approving or revoking **Rinnsale** and viewing the dashboard.
