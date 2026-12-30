//! The pond's answer to a verb, and the comparison with the pond's item list.
//!
//! Put accepts 200 or 201. Patch accepts 200. Delete accepts 204. List accepts
//! 200. A 401 or 403 on any of them is the source-token refusal the fetch
//! long-poll already reports. Any other status is that verb's rejection.
//!
//! A list that the client reports as [`ClientError::UnexpectedStatus`] is
//! classified by the same function as a status on a response. The caller does
//! not match one type for list and another for the other verbs.
//!
//! The comparison is shared (REQ-126, TC-126). A Rinnsal walks its own sources
//! and hands each part in as a [`ListedPart`]: its id, its version, the content
//! hash when the source knows it before reading the bytes, and the custom
//! fields the source compares. [`Pond::fields_match`] and [`Pond::bytes_match`]
//! say whether the pond's stored item is the part, and [`gone`] names the stored
//! ids the walk no longer keeps.

use std::collections::BTreeMap;

use hausteich_client::{ClientError, ClientResponse, ItemSummary};
use serde_json::{Map, Value};

use crate::fetch::SourceTokenRejected;

/// The pond verb a Rinnsal called.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verb {
    /// `PUT` of an item. Accepts 200 and 201.
    Deliver,
    /// `PATCH` of an item. Accepts 200.
    Patch,
    /// `DELETE` of an item. Accepts 204.
    Delete,
    /// The item list. Accepts 200.
    List,
}

/// What the pond's status means for that verb.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Success,
    /// The refusal [`SourceTokenRejected`] the fetch long-poll reports.
    TokenRefused(SourceTokenRejected),
    /// The verb was rejected. The caller names the source and, where the verb
    /// has one, the item.
    Rejected {
        status: u16,
        body: String,
    },
}

/// Classifies a status the pond answered, whether it arrived on a response
/// (deliver, patch, delete) or as [`ClientError::UnexpectedStatus`] (list).
///
/// Any other client error is returned unchanged.
pub fn classify(
    verb: Verb,
    answer: Result<ClientResponse, ClientError>,
) -> Result<Outcome, ClientError> {
    let (status, body) = match answer {
        Ok(response) => (response.status, response.text()),
        Err(ClientError::UnexpectedStatus { status, body }) => (status, body),
        Err(other) => return Err(other),
    };
    Ok(classify_status(verb, status, body))
}

/// One part a Rinnsal's walk listed, as the pond's list entry is compared with
/// it. A source fills in what it knows: a message knows only the folder
/// version, a folder file knows the hash of its bytes and its `size` and
/// `modified`, and a document's names and locator are compared by its own
/// Rinnsal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedPart {
    /// The external id the item is stored under.
    pub id: String,
    /// The version the part would be delivered with.
    pub version: String,
    /// The content hash the source can name without reading its original, when
    /// it can name one. `None` leaves the hash out of the comparison, so a
    /// stored item with the same version is current without the file being
    /// read.
    pub content_hash: Option<String>,
    /// The custom fields the source compares, as a stored item's `fields` holds
    /// them.
    pub fields: Map<String, Value>,
}

impl ListedPart {
    /// A part whose only version is compared.
    pub fn new(id: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            version: version.into(),
            content_hash: None,
            fields: Map::new(),
        }
    }
}

/// What the pond holds for one listed part (REQ-43, REQ-47, REQ-120).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Match {
    /// The stored item is the part: no delivery, no read.
    Current,
    /// The pond holds no item under this id.
    Absent,
    /// The pond holds an item under this id that is not this part.
    Changed,
    /// The version matches, and the source can name a content hash the stored
    /// item does not carry: the item's body is read where the hash needs it and
    /// the hash alone is patched (REQ-120), never a delivery of the text.
    HashToPatch,
}

/// The pond's item list of one source, by id, and the comparison with it.
#[derive(Debug, Clone, Default)]
pub struct Pond {
    items: BTreeMap<String, ItemSummary>,
}

impl Pond {
    /// The list route's answer, by id. A route answers a list, so the order is
    /// not kept.
    pub fn from_listing(items: Vec<ItemSummary>) -> Self {
        Self {
            items: items
                .into_iter()
                .map(|item| (item.id.clone(), item))
                .collect(),
        }
    }

    /// The stored items by id.
    pub fn items(&self) -> &BTreeMap<String, ItemSummary> {
        &self.items
    }

    /// The stored item under an id, as this Rinnsal needs it beyond the
    /// comparison: a message's `fields.flags`, an archive's parent.
    pub fn get(&self, id: &str) -> Option<&ItemSummary> {
        self.items.get(id)
    }

    /// Whether the stored item under this id carries the fields `part` names:
    /// the comparison a source makes without reading its original, such as a
    /// folder file's `size` and `modified` (REQ-43). `Match::Absent` when the
    /// pond has no item, `Match::Current` when every named field is equal.
    pub fn fields_match(&self, part: &ListedPart) -> Match {
        let Some(stored) = self.items.get(&part.id) else {
            return Match::Absent;
        };
        if part
            .fields
            .iter()
            .all(|(name, value)| stored.fields.get(name) == Some(value))
        {
            Match::Current
        } else {
            Match::Changed
        }
    }

    /// Whether the stored item under this id is the bytes `part` would deliver,
    /// once the source has read them: the version and the content hash
    /// (REQ-120). A content hash is hex, so two hashes compare equal when they
    /// differ only by letter case. `Match::HashToPatch` when the version matches
    /// and the hash the source can name is one the stored item does not carry
    /// yet, so the source patches the hash instead of delivering again: the
    /// stored item has none, or the part names none and so carries none.
    pub fn bytes_match(&self, part: &ListedPart) -> Match {
        let Some(stored) = self.items.get(&part.id) else {
            return Match::Absent;
        };
        if stored.version != part.version {
            return Match::Changed;
        }
        match (part.content_hash.as_deref(), stored.content_hash.as_deref()) {
            (Some(_), None) => Match::HashToPatch,
            (Some(hash), Some(stored_hash)) if same_hash(hash, stored_hash) => Match::Current,
            (Some(_), Some(_)) => Match::Changed,
            (None, Some(_)) => Match::Current,
            (None, None) => Match::HashToPatch,
        }
    }
}

/// The stored ids the Rinnsal deletes, sorted (REQ-124).
///
/// `seen` is the walk's answer for each id it looked at: `true` is a part the
/// sync still delivers or keeps, `false` is a part the current rules keep out,
/// and an id left out of the map is not part of the walk's own answer.
///
/// Every id that is not `true` in `seen` is reported. A source names an id the
/// walk did not see with `true` when its own listing still holds it — a folder
/// archive's member the archive holds (REQ-123), an attachment a message still
/// lists (REQ-104) — and leaves it out when it does not.
///
/// The list is of ids, not of removals: a source that removes an item and takes
/// its children with it (REQ-23) still gets every child id here, because the
/// walk no longer keeps it. Whether a child is removed on its own is the
/// server's answer, not this function's.
pub fn gone(pond: &Pond, seen: &BTreeMap<String, bool>) -> Vec<String> {
    pond.items
        .keys()
        .filter(|id| !seen.get(id.as_str()).copied().unwrap_or(false))
        .cloned()
        .collect()
}

/// Whether two content hashes are the same hash: both are lowercase hexadecimal
/// SHA-256 values, so letter case alone does not make them differ.
fn same_hash(left: &str, right: &str) -> bool {
    left.eq_ignore_ascii_case(right)
}

fn classify_status(verb: Verb, status: u16, body: String) -> Outcome {
    if matches!(status, 401 | 403) {
        return Outcome::TokenRefused(SourceTokenRejected { status, body });
    }
    let accepted = match verb {
        Verb::Deliver => matches!(status, 200 | 201),
        Verb::Patch | Verb::List => status == 200,
        Verb::Delete => status == 204,
    };
    if accepted {
        Outcome::Success
    } else {
        Outcome::Rejected { status, body }
    }
}

#[cfg(test)]
mod tests {
    use super::{classify, Outcome, Verb};
    use crate::fetch::SourceTokenRejected;
    use hausteich_client::{ClientError, ClientResponse};

    fn response(status: u16, body: &str) -> ClientResponse {
        ClientResponse {
            status,
            body: body.as_bytes().to_vec(),
            content_type: None,
            retry_after: None,
        }
    }

    #[test]
    fn put_accepts_200_and_201_patch_delete_and_list_accept_one_status() {
        assert!(matches!(
            classify(Verb::Deliver, Ok(response(200, ""))).unwrap(),
            Outcome::Success
        ));
        assert!(matches!(
            classify(Verb::Deliver, Ok(response(201, ""))).unwrap(),
            Outcome::Success
        ));
        assert!(matches!(
            classify(Verb::Patch, Ok(response(200, ""))).unwrap(),
            Outcome::Success
        ));
        assert!(matches!(
            classify(Verb::Delete, Ok(response(204, ""))).unwrap(),
            Outcome::Success
        ));
        assert!(matches!(
            classify(Verb::List, Ok(response(200, ""))).unwrap(),
            Outcome::Success
        ));
    }

    #[test]
    fn a_status_outside_that_verb_is_its_rejection() {
        let cases = [
            (Verb::Deliver, 204),
            (Verb::Patch, 201),
            (Verb::Delete, 200),
            (Verb::List, 201),
            (Verb::Deliver, 422),
            (Verb::List, 500),
        ];
        for (verb, status) in cases {
            let body = format!("status {status}");
            match classify(verb, Ok(response(status, &body))).unwrap() {
                Outcome::Rejected {
                    status: got,
                    body: got_body,
                } => {
                    assert_eq!(got, status);
                    assert_eq!(got_body, body);
                }
                other => panic!("{verb:?} {status} is that verb's rejection, not {other:?}"),
            }
        }
    }

    #[test]
    fn a_401_or_403_on_any_verb_is_the_fetch_loop_token_refusal() {
        let body = "{\"error\":\"nope\"}";
        for verb in [Verb::Deliver, Verb::Patch, Verb::Delete, Verb::List] {
            for status in [401u16, 403] {
                match classify(verb, Ok(response(status, body))).unwrap() {
                    Outcome::TokenRefused(refused) => {
                        assert_eq!(refused.status, status);
                        assert_eq!(refused.body, body);
                        assert_eq!(
                            refused,
                            SourceTokenRejected {
                                status,
                                body: body.to_string(),
                            }
                        );
                        assert_eq!(
                            refused.to_string(),
                            format!(
                                "the source rejected its token with HTTP {status}: {body}; the token may have been revoked"
                            )
                        );
                    }
                    other => panic!("{verb:?} {status} is the token refusal, not {other:?}"),
                }
            }
        }
    }

    #[test]
    fn a_list_unexpected_status_is_classified_as_a_status_on_deliver() {
        let body = "{\"error\":\"nope\"}".to_string();
        for status in [401u16, 403, 500] {
            let from_list = classify(
                Verb::List,
                Err(ClientError::UnexpectedStatus {
                    status,
                    body: body.clone(),
                }),
            )
            .unwrap();
            let from_deliver = classify(Verb::Deliver, Ok(response(status, &body))).unwrap();
            assert_eq!(
                from_list, from_deliver,
                "list status {status} and deliver status {status} are one classification"
            );
        }
        let accepted = classify(
            Verb::List,
            Err(ClientError::UnexpectedStatus {
                status: 200,
                body: body.clone(),
            }),
        )
        .unwrap();
        assert_eq!(accepted, Outcome::Success);
        let created = classify(
            Verb::List,
            Err(ClientError::UnexpectedStatus { status: 201, body }),
        )
        .unwrap();
        assert!(matches!(created, Outcome::Rejected { status: 201, .. }));
    }

    #[test]
    fn a_transport_error_stays_a_client_error() {
        let classified = classify(
            Verb::Deliver,
            Err(ClientError::Io(std::io::Error::other("connection reset"))),
        );
        match classified {
            Err(ClientError::Io(error)) => {
                assert_eq!(error.to_string(), "connection reset");
            }
            other => panic!("a transport error is not a pond status: {other:?}"),
        }
    }
}
