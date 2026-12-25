//! The pad's stick session: its id, the frame count and whether it streams.

use serde_json::Value;

use super::wire;

/// The one stick session of the open pad.
#[derive(Debug, Default)]
pub struct StickStream {
    session: u32,
    seq: u32,
    streaming: bool,
}

impl StickStream {
    /// A pad opened: its sticks are a new session. Returns the release of a
    /// session still streaming, to be sent first: the pilot takes one session
    /// at a time.
    pub fn open(&mut self) -> Option<Value> {
        let release = self.stop();
        self.session = wire::new_session();
        self.seq = 0;
        release
    }

    /// The next stick frame.
    pub fn frame(&mut self, now_ms: u64, axes: [f32; 4], buttons: u32) -> Value {
        self.streaming = true;
        self.seq = self.seq.wrapping_add(1);
        wire::input(self.session, self.seq, now_ms, axes, buttons)
    }

    /// Stop streaming: the release to send, when it was.
    pub fn stop(&mut self) -> Option<Value> {
        std::mem::take(&mut self.streaming).then(|| wire::release(self.session))
    }

    pub fn streaming(&self) -> bool {
        self.streaming
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changing_the_pad_releases_the_old_session_before_the_new_one() {
        let mut s = StickStream::default();
        assert_eq!(s.open(), None);
        let first = s.frame(0, [0.0; 4], 0);
        let release = s.open().expect("the old session is released");
        assert_eq!(release["op"], "release");
        assert_eq!(release["session"], first["session"]);
        let next = s.frame(20, [0.0; 4], 0);
        assert_ne!(next["session"], first["session"]);
        assert_eq!(next["seq"], 1);
        assert_eq!(s.stop().unwrap()["session"], next["session"]);
        assert_eq!(s.stop(), None, "released once");
    }
}
