//! GitHub-specific submit-time concerns.
//!
//! Right now this is just the JSON payload shape for `POST repos/<owner>/<repo>/pulls/<number>/reviews`.
//! Future entries (e.g. error mapping, response parsing) belong here.

use serde_json::{Map, Value};

use crate::forge::submit::{InlineComment, SubmitEvent};

/// Build the JSON body for the GitHub create-review API call.
///
/// `commit_id` is the head SHA the comments were authored against (NOT
/// necessarily the PR's current head — see the stale-head warning in the
/// confirmation modal). `event` controls the published-vs-draft behavior:
/// `SubmitEvent::Draft` omits the `event` field entirely so GitHub creates a
/// PENDING review, per the spec.
pub fn build_review_payload(
    commit_id: &str,
    body: &str,
    event: SubmitEvent,
    comments: &[InlineComment],
) -> Value {
    let mut payload = Map::new();
    payload.insert("commit_id".to_string(), Value::from(commit_id));
    payload.insert("body".to_string(), Value::from(body));
    if let Some(event_str) = event.github_event() {
        payload.insert("event".to_string(), Value::from(event_str));
    }
    payload.insert(
        "comments".to_string(),
        Value::Array(comments.iter().map(inline_comment_json).collect()),
    );
    Value::Object(payload)
}

/// GraphQL mutation that adds a reply to an existing review thread, attached
/// to a pending review. The pending review is published (or kept as a draft)
/// by the caller afterwards.
const ADD_THREAD_REPLY_MUTATION: &str = "mutation($reviewId: ID!, $threadId: ID!, $body: String!) { \
addPullRequestReviewThreadReply(input: {pullRequestReviewId: $reviewId, \
pullRequestReviewThreadId: $threadId, body: $body}) { comment { id } } }";

/// Name of the mutation field that `parse_graphql_mutation_errors` expects
/// in `data` for a successful reply.
pub const ADD_THREAD_REPLY_FIELD: &str = "addPullRequestReviewThreadReply";

/// Build the stdin JSON (`{query, variables}`) for `gh api graphql --input -`
/// that replies to `thread_id` inside the pending review `review_node_id`.
pub fn build_reply_mutation_payload(review_node_id: &str, thread_id: &str, body: &str) -> String {
    serde_json::json!({
        "query": ADD_THREAD_REPLY_MUTATION,
        "variables": {
            "reviewId": review_node_id,
            "threadId": thread_id,
            "body": body,
        },
    })
    .to_string()
}

/// Build the JSON body for `POST .../reviews/<id>/events`, which publishes a
/// pending review. `event` is the GitHub event string (`COMMENT`, ...).
pub fn build_submit_review_payload(event: &str, body: &str) -> String {
    serde_json::json!({ "event": event, "body": body }).to_string()
}

/// Check a GraphQL mutation response. GitHub returns HTTP 200 with an
/// `errors` array for failed mutations, so exit status alone is not enough:
/// a non-empty `errors` array, or a missing/null `data.<field>`, is a failure.
/// Returns the error text to show to the user.
pub fn parse_graphql_mutation_errors(output: &str, field: &str) -> Result<(), String> {
    let value: Value = serde_json::from_str(output)
        .map_err(|err| format!("unreadable GraphQL response: {err}"))?;
    if let Some(errors) = value.get("errors").and_then(Value::as_array)
        && !errors.is_empty()
    {
        let messages: Vec<&str> = errors
            .iter()
            .map(|e| {
                e.get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown error")
            })
            .collect();
        return Err(messages.join("; "));
    }
    match value.get("data").and_then(|d| d.get(field)) {
        Some(v) if !v.is_null() => Ok(()),
        _ => Err(format!("GraphQL response missing `data.{field}`")),
    }
}

fn inline_comment_json(comment: &InlineComment) -> Value {
    let mut obj = Map::new();
    obj.insert(
        "path".to_string(),
        Value::from(comment.path.to_string_lossy().to_string()),
    );
    obj.insert("line".to_string(), Value::from(comment.line));
    obj.insert("side".to_string(), Value::from(comment.side.as_str()));
    obj.insert("body".to_string(), Value::from(comment.body.clone()));
    if let Some(start) = comment.start_line {
        obj.insert("start_line".to_string(), Value::from(start));
    }
    if let Some(start_side) = comment.start_side {
        obj.insert("start_side".to_string(), Value::from(start_side.as_str()));
    }
    Value::Object(obj)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::forge::submit::GhSide;
    use std::path::PathBuf;

    fn inline(line: u32) -> InlineComment {
        InlineComment {
            path: PathBuf::from("src/lib.rs"),
            line,
            side: GhSide::Right,
            counterpart_line: None,
            start_line: None,
            start_side: None,
            range_anchors: None,
            old_path: None,
            body: "[ISSUE] boom".to_string(),
            comment_id: "test-comment-id".to_string(),
        }
    }

    #[test]
    fn should_build_reply_mutation_payload_with_variables() {
        // given / when
        let payload = build_reply_mutation_payload("PRR_1", "PRRT_9", "line one\n\"quoted\"");
        // then
        let value: Value = serde_json::from_str(&payload).unwrap();
        assert!(
            value["query"]
                .as_str()
                .unwrap()
                .contains("addPullRequestReviewThreadReply")
        );
        assert_eq!(value["variables"]["reviewId"], "PRR_1");
        assert_eq!(value["variables"]["threadId"], "PRRT_9");
        assert_eq!(value["variables"]["body"], "line one\n\"quoted\"");
    }

    #[test]
    fn should_reject_graphql_response_with_errors_array() {
        // given
        let output = r#"{"data":{"addPullRequestReviewThreadReply":null},"errors":[{"message":"Could not resolve"}]}"#;
        // when
        let result = parse_graphql_mutation_errors(output, ADD_THREAD_REPLY_FIELD);
        // then
        assert_eq!(result, Err("Could not resolve".to_string()));
    }

    #[test]
    fn should_reject_graphql_response_missing_mutation_field() {
        // given / when / then
        assert!(parse_graphql_mutation_errors(r#"{"data":{}}"#, ADD_THREAD_REPLY_FIELD).is_err());
        assert!(parse_graphql_mutation_errors("not json", ADD_THREAD_REPLY_FIELD).is_err());
    }

    #[test]
    fn should_accept_graphql_response_with_mutation_data() {
        // given
        let output = r#"{"data":{"addPullRequestReviewThreadReply":{"comment":{"id":"C_1"}}}}"#;
        // when / then
        assert!(parse_graphql_mutation_errors(output, ADD_THREAD_REPLY_FIELD).is_ok());
    }

    #[test]
    fn should_emit_commit_id_body_event_and_comments_for_comment_event() {
        let payload =
            build_review_payload("abc1234", "body text", SubmitEvent::Comment, &[inline(42)]);
        assert_eq!(payload["commit_id"], "abc1234");
        assert_eq!(payload["body"], "body text");
        assert_eq!(payload["event"], "COMMENT");
        let comments = payload["comments"].as_array().expect("comments array");
        assert_eq!(comments.len(), 1);
        assert_eq!(comments[0]["path"], "src/lib.rs");
        assert_eq!(comments[0]["line"], 42);
        assert_eq!(comments[0]["side"], "RIGHT");
        assert_eq!(comments[0]["body"], "[ISSUE] boom");
    }

    #[test]
    fn should_emit_event_approve_for_approve_submission() {
        let payload = build_review_payload("sha", "body", SubmitEvent::Approve, &[]);
        assert_eq!(payload["event"], "APPROVE");
    }

    #[test]
    fn should_emit_event_request_changes_for_request_changes_submission() {
        let payload = build_review_payload("sha", "body", SubmitEvent::RequestChanges, &[]);
        assert_eq!(payload["event"], "REQUEST_CHANGES");
    }

    #[test]
    fn should_omit_event_for_draft_submission() {
        let payload = build_review_payload("sha", "body", SubmitEvent::Draft, &[]);
        assert!(
            payload
                .as_object()
                .is_some_and(|m| !m.contains_key("event"))
        );
    }

    #[test]
    fn should_include_start_line_and_start_side_for_multi_line_comment() {
        let inline = InlineComment {
            path: PathBuf::from("src/main.rs"),
            line: 20,
            side: GhSide::Left,
            counterpart_line: None,
            start_line: Some(15),
            start_side: Some(GhSide::Left),
            range_anchors: None,
            old_path: None,
            body: "ranged".to_string(),
            comment_id: "test-comment-id".to_string(),
        };
        let payload = build_review_payload("sha", "", SubmitEvent::Comment, &[inline]);
        let comment = &payload["comments"][0];
        assert_eq!(comment["start_line"], 15);
        assert_eq!(comment["start_side"], "LEFT");
        assert_eq!(comment["line"], 20);
        assert_eq!(comment["side"], "LEFT");
    }

    #[test]
    fn should_emit_empty_comments_array_when_none_supplied() {
        let payload = build_review_payload("sha", "body", SubmitEvent::Comment, &[]);
        assert_eq!(payload["comments"].as_array().map(|a| a.len()), Some(0));
    }

    #[test]
    fn should_use_left_side_when_inline_targets_old_side() {
        let inline = InlineComment {
            path: PathBuf::from("a.rs"),
            line: 7,
            side: GhSide::Left,
            counterpart_line: None,
            start_line: None,
            start_side: None,
            range_anchors: None,
            old_path: None,
            body: String::new(),
            comment_id: "test-comment-id".to_string(),
        };
        let payload = build_review_payload("sha", "", SubmitEvent::Comment, &[inline]);
        assert_eq!(payload["comments"][0]["side"], "LEFT");
    }
}
