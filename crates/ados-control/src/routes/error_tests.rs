//! Byte goldens for each error body shape. Clients parse these bodies, so a test
//! compares the serialized bytes, not a re-parsed value.

use super::*;

async fn wire(resp: Response) -> (StatusCode, String) {
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

#[tokio::test]
async fn detail_shape_is_a_bare_string() {
    let (status, body) =
        wire(ApiError::detail(StatusCode::NOT_FOUND, "Not Found").into_response()).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body, r#"{"detail":"Not Found"}"#);
    // The long-standing helper answers the same bytes.
    let (_, legacy) = wire(crate::routes::detail(StatusCode::NOT_FOUND, "Not Found")).await;
    assert_eq!(legacy, body);
}

#[tokio::test]
async fn coded_shape_is_the_error_object() {
    let (status, body) = wire(coded(
        StatusCode::SERVICE_UNAVAILABLE,
        "E_PIC_UNAVAILABLE",
        "daemon down",
    ))
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        body,
        r#"{"detail":{"error":{"code":"E_PIC_UNAVAILABLE","message":"daemon down"}}}"#
    );
    let (_, bare) = wire(code_only(StatusCode::CONFLICT, "E_BUSY")).await;
    assert_eq!(bare, r#"{"detail":{"error":{"code":"E_BUSY"}}}"#);
    let (_, extra) = wire(
        ApiError::coded(StatusCode::NOT_FOUND, "E_WRONG_ROLE")
            .with("required", "receiver")
            .into_response(),
    )
    .await;
    assert_eq!(
        extra,
        r#"{"detail":{"error":{"code":"E_WRONG_ROLE","required":"receiver"}}}"#
    );
}

#[tokio::test]
async fn flat_shape_carries_the_code_as_the_error() {
    let (status, body) = wire(
        ApiError::flat(StatusCode::INTERNAL_SERVER_ERROR, "apply_failed")
            .message("radio refused")
            .into_response(),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        body,
        r#"{"detail":{"error":"apply_failed","message":"radio refused"}}"#
    );
}

#[tokio::test]
async fn nested_value_matches_the_hand_built_body() {
    let error = json!({"code": "E_NOT_IN_MESH"});
    let (_, body) = wire(nested(StatusCode::NOT_FOUND, error.clone())).await;
    let hand = (
        StatusCode::NOT_FOUND,
        Json(json!({ "detail": { "error": error } })),
    )
        .into_response();
    assert_eq!(body, wire(hand).await.1);
}

#[tokio::test]
async fn profile_mismatch_golden() {
    let (status, body) = wire(profile_mismatch()).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        body,
        r#"{"detail":{"error":{"code":"E_PROFILE_MISMATCH"}}}"#
    );
}
