//! The pad's stick session: its id, the frame count, the drone it flies and
//! whether it streams.

use serde_json::Value;

use super::wire;

/// The one stick session of the open pad.
#[derive(Debug, Default)]
pub struct StickStream {
    session: u32,
    seq: u32,
    /// The device id of the drone it flies.
    target: Option<String>,
    /// The sticks stream to it now.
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

    /// Fly `target`. For another drone this is a new session, and the pad leaves
    /// the drone flown until now ([`StickStream::leave`]).
    pub fn aim(&mut self, target: Option<&str>) -> Vec<Value> {
        if self.target.as_deref() == target {
            return Vec::new();
        }
        let left = self.leave();
        self.open();
        self.target = target.map(str::to_owned);
        left
    }

    /// The frames that take the pad away from its drone, in the order to send
    /// them: the release of its sticks while they stream, then the goodbye.
    pub fn leave(&mut self) -> Vec<Value> {
        let release = self.stop();
        release
            .into_iter()
            .chain(self.target.as_deref().map(wire::bye))
            .collect()
    }

    /// The next stick frame, `None` with no drone to fly.
    pub fn frame(&mut self, now_ms: u64, axes: [f32; 4], buttons: u32) -> Option<Value> {
        let target = self.target.as_deref()?;
        self.streaming = true;
        self.seq = self.seq.wrapping_add(1);
        Some(wire::input(
            self.session,
            self.seq,
            now_ms,
            axes,
            buttons,
            target,
        ))
    }

    /// Stop streaming: the release to send, when it was.
    pub fn stop(&mut self) -> Option<Value> {
        let was = std::mem::take(&mut self.streaming);
        let target = self.target.as_deref().filter(|_| was)?;
        Some(wire::release(self.session, target))
    }

    pub fn streaming(&self) -> bool {
        self.streaming
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn aimed() -> StickStream {
        let mut s = StickStream::default();
        s.aim(Some("drone-0001"));
        s
    }

    #[test]
    fn changing_the_pad_releases_the_old_session_before_the_new_one() {
        let mut s = aimed();
        assert_eq!(s.open(), None);
        let first = s.frame(0, [0.0; 4], 0).unwrap();
        let release = s.open().expect("the old session is released");
        assert_eq!(release["op"], "release");
        assert_eq!(release["session"], first["session"]);
        let next = s.frame(20, [0.0; 4], 0).unwrap();
        assert_ne!(next["session"], first["session"]);
        assert_eq!(next["seq"], 1);
        assert_eq!(s.stop().unwrap()["session"], next["session"]);
        assert_eq!(s.stop(), None, "released once");
    }

    #[test]
    fn another_drone_releases_the_one_flown_and_starts_a_new_session() {
        let mut s = aimed();
        let first = s.frame(0, [0.0; 4], 0).unwrap();
        assert_eq!(first["target_device"], "drone-0001");
        assert!(s.aim(Some("drone-0001")).is_empty(), "the same drone");
        let left = s.aim(Some("drone-0002"));
        let ops: Vec<_> = left
            .iter()
            .map(|f| (&f["op"], &f["target_device"]))
            .collect();
        assert_eq!(
            ops,
            [
                (&"release".into(), &"drone-0001".into()),
                (&"bye".into(), &"drone-0001".into())
            ]
        );
        assert_eq!(left[0]["session"], first["session"]);
        assert_eq!(left[1]["sid"], first["sid"]);
        let next = s.frame(20, [0.0; 4], 0).unwrap();
        assert_eq!(
            (&next["target_device"], &next["seq"]),
            (&"drone-0002".into(), &1.into())
        );
        assert_ne!(next["session"], first["session"]);
        // The same pad to either drone.
        assert_eq!(next["sid"], first["sid"]);
        // One it never streamed to had only its presses, and is left as well.
        let mut idle = aimed();
        assert_eq!(idle.aim(None), [wire::bye("drone-0001")]);
    }

    #[test]
    fn with_no_drone_there_is_no_frame() {
        let mut s = aimed();
        s.frame(0, [0.0; 4], 0);
        assert_eq!(s.aim(None).len(), 2);
        assert_eq!(s.frame(20, [1.0; 4], 0), None);
        assert!(!s.streaming());
        assert_eq!(s.stop(), None);
    }
}
