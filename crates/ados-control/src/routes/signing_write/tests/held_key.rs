//! The key the node holds for its own frames, across enrollment, rotation and
//! disable.

use ados_protocol::mavlink_signing::{NodeKeys, KEY_FILE};

use super::*;

const OLD: Key = [5; KEY_LEN];
const NEW: Key = [6; KEY_LEN];

/// A node with `mavlink.agent_signing` set to `signing`, holding `current`.
struct Node {
    dir: tempfile::TempDir,
}

impl Node {
    fn new(signing: bool, current: Option<Key>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.yaml"),
            format!("mavlink:\n  agent_signing: {signing}\n"),
        )
        .unwrap();
        let node = Self { dir };
        NodeKeys {
            current,
            pending: None,
        }
        .save(&node.key_file())
        .unwrap();
        node
    }

    fn key_file(&self) -> std::path::PathBuf {
        self.dir.path().join(KEY_FILE)
    }

    /// The `(current, pending)` keys on file.
    fn held(&self) -> (Option<Key>, Option<Key>) {
        let keys = NodeKeys::load(&self.key_file());
        (keys.current, keys.pending)
    }

    fn sock(&self) -> std::path::PathBuf {
        self.dir.path().join("mavlink.sock")
    }

    /// Enroll `NEW` against an FC that answers with `replies`.
    async fn enroll(&self, holds: Option<bool>, replies: Vec<Vec<u8>>) -> Value {
        let server = fake_router(UnixListener::bind(self.sock()).unwrap(), 2, replies);
        let resp = enroll_fc(
            State(state_with_mavlink(self.sock(), true)),
            Json(new_key(holds)),
        )
        .await
        .into_response();
        server.await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        body_json(resp).await
    }

    /// Disable signing against an FC that answers with `replies`.
    async fn disable(&self, replies: Vec<Vec<u8>>) -> Value {
        let server = fake_router(UnixListener::bind(self.sock()).unwrap(), 1, replies);
        let resp = disable_on_fc(State(state_with_mavlink(self.sock(), true)), None)
            .await
            .into_response();
        server.await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        body_json(resp).await
    }
}

fn new_key(holds: Option<bool>) -> EnrollRequest {
    EnrollRequest {
        agent_holds_key: holds,
        ..enroll_body(&NEW)
    }
}

#[tokio::test]
async fn a_verified_enrollment_stores_the_key_0600() {
    use std::os::unix::fs::PermissionsExt;
    let node = Node::new(true, None);
    let value = node
        .enroll(Some(true), vec![sign(fc_heartbeat(1), &NEW)])
        .await;
    assert_eq!(value["agent_holds_key"], json!(true));
    assert_eq!(node.held(), (Some(NEW), None));
    let mode = std::fs::metadata(node.key_file())
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[tokio::test]
async fn a_node_with_agent_signing_off_stores_no_key() {
    let node = Node::new(false, None);
    let value = node
        .enroll(Some(true), vec![sign(fc_heartbeat(1), &NEW)])
        .await;
    assert_eq!(value["agent_holds_key"], json!(false));
    assert!(!node.key_file().exists());
}

/// A caller that says nothing about the node keeps the node as it was: one
/// that signs goes on signing, with the new key.
#[tokio::test]
async fn a_rotation_carries_over_to_a_node_that_holds_a_key() {
    let node = Node::new(true, Some(OLD));
    let value = node.enroll(None, vec![sign(fc_heartbeat(1), &NEW)]).await;
    assert_eq!(value["agent_holds_key"], json!(true));
    assert_eq!(node.held(), (Some(NEW), None));

    let node = Node::new(true, None);
    let value = node.enroll(None, vec![sign(fc_heartbeat(1), &NEW)]).await;
    assert_eq!(value["agent_holds_key"], json!(false));
    assert_eq!(node.held(), (None, None));
}

#[tokio::test]
async fn an_unverified_rotation_keeps_the_working_key() {
    let node = Node::new(true, Some(OLD));
    let value = node.enroll(None, vec![sign(fc_heartbeat(1), &OLD)]).await;
    assert_eq!(value["verified"], json!(false));
    assert_eq!(node.held(), (Some(OLD), Some(NEW)));
}

/// The request dies after the key went out: the FC may hold either key, so the
/// node holds both.
#[tokio::test]
async fn an_interrupted_rotation_keeps_both_keys() {
    let node = Node::new(true, Some(OLD));
    let server = fake_router(UnixListener::bind(node.sock()).unwrap(), 1, vec![]);
    let request = tokio::spawn(enroll_fc(
        State(state_with_mavlink(node.sock(), true)),
        Json(new_key(None)),
    ));
    server.await.unwrap();
    request.abort();
    assert!(request.await.unwrap_err().is_cancelled());
    assert_eq!(node.held(), (Some(OLD), Some(NEW)));
}

/// The FC takes the new key only, so a node that is not to have it is left
/// with nothing that works.
#[tokio::test]
async fn a_verified_rotation_without_the_node_removes_its_dead_key() {
    let node = Node::new(true, Some(OLD));
    let value = node
        .enroll(Some(false), vec![fc_heartbeat(1), fc_heartbeat(1)])
        .await;
    assert_eq!(value["verified"], json!(false));
    assert_eq!(node.held(), (Some(OLD), None), "nothing proven, kept");

    std::fs::remove_file(node.sock()).unwrap();
    let value = node
        .enroll(Some(false), vec![sign(fc_heartbeat(1), &NEW)])
        .await;
    assert_eq!(value["agent_holds_key"], json!(false));
    assert_eq!(node.held(), (None, None));
}

#[tokio::test]
async fn a_key_that_cannot_be_stored_is_not_sent() {
    let node = Node::new(true, None);
    // A directory in the key file's place refuses the write.
    std::fs::create_dir(node.key_file()).unwrap();
    let listener = UnixListener::bind(node.sock()).unwrap();
    let server = tokio::spawn(async move {
        let (mut conn, _) = listener.accept().await.unwrap();
        let mut sent = Vec::new();
        conn.read_to_end(&mut sent).await.unwrap();
        sent
    });
    let resp = enroll_fc(
        State(state_with_mavlink(node.sock(), true)),
        Json(new_key(Some(true))),
    )
    .await
    .into_response();
    assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let value = body_json(resp).await;
    assert!(value.get("partially_applied").is_none());
    assert!(server.await.unwrap().is_empty());
}

#[tokio::test]
async fn a_verified_disable_deletes_the_held_key() {
    let node = Node::new(true, Some(OLD));
    let value = node.disable(vec![fc_heartbeat(1)]).await;
    assert_eq!(value["verified"], json!(true));
    assert!(!node.key_file().exists());
}

/// The FC still signs. Another component of the vehicle never does, and says
/// nothing about it.
#[tokio::test]
async fn an_unverified_disable_keeps_the_held_key() {
    let mut gimbal = fc_heartbeat(1);
    gimbal[6] = 154;
    let node = Node::new(true, Some(OLD));
    let value = node
        .disable(vec![sign(fc_heartbeat(1), &OLD), gimbal])
        .await;
    assert_eq!(value["verified"], json!(false));
    assert_eq!(node.held(), (Some(OLD), None));
}
