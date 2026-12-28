use super::*;
use ados_link_model::encoder::EncoderSettings;
use ados_link_model::encoder::LeaseView;
use axum::body::Body;
use axum::http::Request;
use serde_json::json;
use tower::util::ServiceExt;

/// The typed body as the JSON value clients read, checked for sorted key
/// order (its pre-typing wire bytes).
fn applied_body(applied: &EncoderState) -> Value {
    let typed = super::applied_body(applied);
    crate::routes::wire::assert_sorted_wire(&typed);
    serde_json::to_value(typed).unwrap()
}

fn main_state() -> EncoderState {
    EncoderState::new(
        VideoTier::Main,
        None,
        EncoderSettings {
            width: 1280,
            height: 720,
            fps: 30,
            bitrate_kbps: 4000,
        },
    )
}

fn query(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

#[test]
fn the_response_reports_what_was_applied_including_an_active_clamp() {
    let clamped = EncoderState::new(
        VideoTier::Main,
        Some(1200),
        EncoderSettings {
            width: 1280,
            height: 720,
            fps: 30,
            bitrate_kbps: 1200,
        },
    );
    let body = applied_body(&clamped);
    assert_eq!(body["tier"], "main");
    assert_eq!(body["width"], 1280);
    assert_eq!(body["fps"], 30);
    // The applied bitrate is the clamped one, not the tier's nominal
    // 4000 — reporting 4000 here would tell the operator the link is fine.
    assert_eq!(body["bitrate_kbps"], 1200);
    assert_eq!(body["ceiling_kbps"], 1200);
}

#[test]
fn an_unclamped_thumb_reports_a_null_ceiling() {
    let st = EncoderState::new(
        VideoTier::Thumb,
        None,
        EncoderSettings {
            width: 320,
            height: 180,
            fps: 1,
            bitrate_kbps: 50,
        },
    );
    let body = applied_body(&st);
    assert_eq!(body["tier"], "thumb");
    assert_eq!(body["bitrate_kbps"], 50);
    assert!(body["ceiling_kbps"].is_null());
    assert_eq!(body["leases"], json!([]));
}

#[test]
fn the_response_carries_the_base_tier_the_leases_and_the_second_encode() {
    let mut st = main_state();
    st.base_tier = VideoTier::Thumb;
    st.dual = true;
    st.leases = vec![
        LeaseView {
            holder: "gcs-1".to_string(),
            radio: false,
            tier: VideoTier::Main,
            expires_in_s: Some(12.5),
        },
        LeaseView {
            holder: "vision".to_string(),
            radio: false,
            tier: VideoTier::Low,
            expires_in_s: None,
        },
    ];
    st.encoder_respawns = 3;
    st.radio_tier = Some(VideoTier::Thumb);
    let body = applied_body(&st);
    assert_eq!(body["tier"], "main");
    assert_eq!(body["base_tier"], "thumb");
    assert_eq!(body["encoder_respawns"], 3);
    assert_eq!(body["radio_tier"], "thumb");
    assert_eq!(body["ceiling_deferred"], false);
    assert_eq!(
        body["leases"],
        json!([
            {"holder": "gcs-1", "radio": false, "tier": "main", "expires_in_s": 12.5},
            {"holder": "vision", "radio": false, "tier": "low", "expires_in_s": null},
        ])
    );
    assert_eq!(body["dual"], true);
}

#[test]
fn a_body_without_a_holder_is_the_plain_set() {
    assert_eq!(
        parse_post(&json!({"tier": "main"})),
        Ok(TierRequest::Set(VideoTier::Main))
    );
    assert_eq!(
        parse_post(&json!({"tier": "thumb", "holder": null})),
        Ok(TierRequest::Set(VideoTier::Thumb))
    );
    // A lease length without a holder changes nothing about the plain set.
    assert_eq!(
        parse_post(&json!({"tier": "main", "ttl_s": 500})),
        Ok(TierRequest::Set(VideoTier::Main))
    );
    for bad in [
        json!({}),
        json!({"tier": "Main"}),
        json!({"tier": 1}),
        Value::Null,
    ] {
        assert!(parse_post(&bad).is_err(), "{bad}");
    }
}

#[test]
fn a_body_with_a_holder_is_a_lease_on_its_tier_defaulting_to_30_s() {
    assert_eq!(
        parse_post(&json!({"tier": "main", "holder": "gcs-1"})),
        Ok(TierRequest::Lease {
            holder: "gcs-1".to_string(),
            tier: VideoTier::Main,
            ttl_s: 30,
            radio: false,
        })
    );
    assert_eq!(
        parse_post(&json!({"tier": "main", "holder": "gcs-1", "ttl_s": null})),
        Ok(TierRequest::Lease {
            holder: "gcs-1".to_string(),
            tier: VideoTier::Main,
            ttl_s: 30,
            radio: false,
        })
    );
    for ttl_s in [5, 120] {
        assert_eq!(
            parse_post(&json!({"tier": "main", "holder": "mc:tab.7_x", "ttl_s": ttl_s})),
            Ok(TierRequest::Lease {
                holder: "mc:tab.7_x".to_string(),
                tier: VideoTier::Main,
                ttl_s,
                radio: false,
            })
        );
    }
}

#[test]
fn a_lease_length_outside_5_to_120_or_not_an_integer_is_rejected() {
    for ttl_s in [
        json!(4),
        json!(121),
        json!(0),
        json!(-5),
        json!(30.5),
        json!("30"),
        json!(true),
    ] {
        let body = json!({"tier": "main", "holder": "gcs-1", "ttl_s": ttl_s});
        assert!(parse_post(&body).is_err(), "{body}");
    }
}

#[test]
fn a_holder_outside_the_charset_or_length_is_rejected() {
    let longest = "a".repeat(64);
    assert!(parse_post(&json!({"tier": "main", "holder": longest})).is_ok());
    let too_long = "a".repeat(65);
    for holder in [
        json!(""),
        json!(too_long),
        json!("has space"),
        json!("a/b"),
        json!("caf\u{e9}"),
        json!(7),
        json!("vision"),
    ] {
        let body = json!({"tier": "main", "holder": holder});
        assert!(parse_post(&body).is_err(), "{body}");
    }
}

/// Every tier can be leased: a holder that wants less is a claim, not a release.
#[test]
fn a_lease_can_ask_for_any_tier() {
    for tier in VideoTier::ALL {
        assert_eq!(
            parse_post(&json!({"tier": tier.as_str(), "holder": "gcs-1", "ttl_s": 10})),
            Ok(TierRequest::Lease {
                holder: "gcs-1".to_string(),
                tier,
                ttl_s: 10,
                radio: false,
            })
        );
    }
}

#[test]
fn a_release_query_needs_a_valid_holder() {
    assert_eq!(
        parse_release_query(&query(&[("holder", "gcs-1")])),
        Ok("gcs-1".to_string())
    );
    assert!(parse_release_query(&query(&[])).is_err());
    assert!(parse_release_query(&query(&[("holder", "")])).is_err());
    assert!(parse_release_query(&query(&[("holder", "a b")])).is_err());
    assert!(parse_release_query(&query(&[("other", "gcs-1")])).is_err());
}

/// Send one request through a freshly built router on a node of `profile`.
async fn send(profile: &str, method: &str, uri: &str, body: &str) -> (StatusCode, String) {
    let (_dir, state) = crate::routes::recording_route_tests::state_for_profile(profile);
    let router = crate::routes::build_router(crate::front::FrontState::new(state), false);
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let resp = router.oneshot(request).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).to_string())
}

#[tokio::test]
async fn a_ground_station_answers_profile_mismatch_on_every_method() {
    for (method, uri, body) in [
        ("GET", "/api/video/tier", ""),
        ("POST", "/api/video/tier", r#"{"tier":"main"}"#),
        (
            "POST",
            "/api/video/tier",
            r#"{"tier":"main","holder":"gcs-1","ttl_s":30}"#,
        ),
        ("DELETE", "/api/video/tier?holder=gcs-1", ""),
    ] {
        let (status, text) = send("ground_station", method, uri, body).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}: {text}");
        assert!(
            text.contains("E_PROFILE_MISMATCH"),
            "{method} {uri} missed its handler: {text}"
        );
    }
}

#[tokio::test]
async fn a_drone_rejects_a_bad_lease_request_before_touching_the_encoder() {
    for (method, uri, body) in [
        ("DELETE", "/api/video/tier", ""),
        ("DELETE", "/api/video/tier?holder=", ""),
        ("DELETE", "/api/video/tier?holder=a%20b", ""),
        (
            "POST",
            "/api/video/tier",
            r#"{"tier":"main","holder":"gcs-1","ttl_s":121}"#,
        ),
        (
            "POST",
            "/api/video/tier",
            r#"{"tier":"main","holder":"a/b"}"#,
        ),
    ] {
        let (status, text) = send("drone", method, uri, body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{method} {uri}: {text}");
        assert!(text.contains("detail"), "{method} {uri}: {text}");
    }
}

#[test]
fn a_lease_says_whether_it_is_for_the_radio() {
    let ask = |radio: Value| {
        parse_post(&json!({"tier": "low", "holder": "fleet-gs-radio", "ttl_s": 60, "radio": radio}))
    };
    for (sent, want) in [
        (json!(true), true),
        (json!(false), false),
        (Value::Null, false),
    ] {
        let Ok(TierRequest::Lease { radio, .. }) = ask(sent) else {
            panic!("a lease");
        };
        assert_eq!(radio, want);
    }
    assert!(ask(json!("yes")).is_err());
}
