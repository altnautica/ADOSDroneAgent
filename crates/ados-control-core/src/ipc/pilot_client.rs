//! One request/reply exchange with the pilot's command socket (`pilot.v1`:
//! length-prefixed msgpack). The pilot interleaves pushed frames with replies on
//! one connection, so the exchange reads until the frame whose `op` is the
//! expected reply, all within the caller's deadline.

use std::path::Path;
use std::time::Duration;

use ados_protocol::local_socket::UnixStream;
use ados_protocol::pilot;
use serde_json::Value;

/// Write the encoded request `body` to the pilot at `socket` and return the
/// first reply whose `op` is `reply_op`, as JSON with its `op` key removed.
pub async fn request(
    socket: &Path,
    body: &[u8],
    reply_op: &str,
    bound: Duration,
) -> std::io::Result<Value> {
    let exchange = async {
        let stream = UnixStream::connect(socket).await?;
        let (mut rd, mut wr) = stream.into_split();
        pilot::write_msg(&mut wr, body)
            .await
            .map_err(std::io::Error::other)?;
        loop {
            let Some(frame) = pilot::read_msg(&mut rd)
                .await
                .map_err(std::io::Error::other)?
            else {
                return Err(std::io::Error::other("pilot closed"));
            };
            if let Ok((op, v)) = pilot::peek_op(&frame) {
                if op == reply_op {
                    let mut v = serde_json::to_value(&v).map_err(std::io::Error::other)?;
                    if let Some(m) = v.as_object_mut() {
                        m.remove("op");
                    }
                    return Ok(v);
                }
            }
        }
    };
    tokio::time::timeout(bound, exchange)
        .await
        .map_err(|_| std::io::Error::other("pilot timeout"))?
}
