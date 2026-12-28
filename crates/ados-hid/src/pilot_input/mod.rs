//! Native controller flight on the ground station (DualShock 4 and any
//! standard pad): sticks and the safety buttons go to the drone's pilot through
//! the ground station's relay socket, the lightbar and rumble follow the drone's
//! pilot state, and the binding file from Settings › Controls drives the
//! native gestures.
//!
//! The pad flies the drone selected on the ground station
//! ([`ados_link_model::pilot_target`]), and every frame names it. With no
//! certain drone nothing is sent, and the runtime sidecar says why.
//!
//! * [`spec`] — the cockpit-spec controller table, compiled in.
//! * [`pad`] — evdev state onto controls, conditioning, the `buttons` bitfield.
//! * [`gestures`] — tap/hold bindings with combos and conditions.
//! * [`bindings`] — the binding document, its locked-action check, the native subset.
//! * [`feedback`] — lightbar state and colour, rumble cues and the pulse queue.
//! * [`status`] — the control mode in force and the emergency latch.
//! * [`rc`] — an EdgeTX/OpenTX radio's channels, sticks and switch actions.
//! * [`wire`] — `pilot.v1` frames.
//! * [`repeat`] — each action again until the drone echoes it.
//! * [`stream`] — the pad's stick session.
//! * [`link`] — the relay socket and the drone it is about.
//! * `linux`, `runner` — the device IO and the 50 Hz loop (Linux only).

pub mod bindings;
pub mod feedback;
pub mod gestures;
pub mod link;
#[cfg(target_os = "linux")]
pub mod linux;
pub mod pad;
pub mod rc;
pub mod repeat;
#[cfg(target_os = "linux")]
pub mod runner;
pub mod spec;
pub mod status;
pub mod stream;
pub mod wire;
