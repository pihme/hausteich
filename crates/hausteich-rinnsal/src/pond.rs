//! One classification of a pond answer for list, deliver, patch and delete.
//!
//! Put accepts 200 or 201. Patch accepts 200. Delete accepts 204. List accepts
//! 200. A 401 or 403 on any of them is the source-token refusal the fetch
//! long-poll already reports. Any other status is that verb's rejection.
//!
//! A list that the client reports as [`ClientError::UnexpectedStatus`] is
//! classified by the same function as a status on a response. The caller does
//! not match one type for list and another for the other verbs.

use hausteich_client::{ClientError, ClientResponse};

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
