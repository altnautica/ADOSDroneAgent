//! Which channel each group is on when the settings change under its drones.
//!
//! A drone stays on the channel it was moved to, and one that only has the radio
//! cannot be told of another once its group has left. So a group beside the first
//! keeps its channel for as long as drones are registered on it, whatever the
//! settings say now, and the station asks for them to be moved off first. The
//! channels are kept in a file, so a restart with new settings knows them.
//!
//! The first group is not kept back: it is the station's own channel, which a
//! drone finds again by itself, being the one it was paired on.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use ados_link_model::config::{RadioAdaptersConfig, FIRST_GROUP};

/// The channel each group last ran on, by group.
pub(in crate::daemon) const GROUP_CHANNELS_PATH: &str = "/var/lib/ados/radio-group-channels.json";

/// Remembers the channels, and what the operator is told about them.
pub(super) struct GroupChannels {
    path: PathBuf,
    kept: BTreeMap<String, u8>,
    pub(super) notes: Vec<String>,
}

impl GroupChannels {
    pub(super) fn load(path: PathBuf) -> Self {
        Self {
            kept: load(&path),
            path,
            notes: Vec::new(),
        }
    }

    /// Put the groups in `held` back on the channels their drones are on, and take
    /// those from any other group.
    pub(super) fn keep(
        &mut self,
        cfg: &mut RadioAdaptersConfig,
        held: &BTreeSet<String>,
        home: u8,
    ) {
        self.notes.clear();
        let mut taken = BTreeSet::new();
        for g in cfg.groups.iter_mut().filter(|g| g.id != FIRST_GROUP) {
            let Some(on) = self.kept.get(&g.id).filter(|_| held.contains(&g.id)) else {
                continue;
            };
            taken.insert(*on);
            if let Some(wanted) = g.channel.filter(|c| c != on) {
                self.notes.push(format!(
                    "Radio group {} stays on channel {on}, where its drones are. Move them to another group and restart the radio to put it on channel {wanted}.",
                    g.id
                ));
                g.channel = Some(*on);
            }
        }
        for g in cfg.groups.iter_mut().filter(|g| g.id != FIRST_GROUP) {
            let stays = held.contains(&g.id) && self.kept.contains_key(&g.id);
            if !stays && g.channel.is_some_and(|c| taken.contains(&c)) {
                g.channel = None;
            }
        }
        let usable = cfg.groups(home);
        let left_out = cfg
            .groups
            .iter()
            .filter(|g| !usable.iter().any(|u| u.id == g.id));
        self.notes.extend(left_out.map(|g| {
            format!(
                "Radio group {} does not run: another group is on its channel, or the radio does not have it.",
                g.id
            )
        }));
    }

    /// The groups run on these channels now. One that does not run keeps the
    /// channel it had: its drones are still there.
    pub(super) fn running(&mut self, groups: &[(String, u8)]) {
        let mut now = self.kept.clone();
        now.extend(groups.iter().cloned());
        if groups.len() < 2 || now == self.kept {
            return;
        }
        match serde_json::to_vec(&now)
            .map_err(std::io::Error::from)
            .and_then(|b| ados_protocol::sidecar::write_durable(&self.path, &b))
        {
            Ok(()) => self.kept = now,
            Err(e) => tracing::warn!(error = %e, "ground_group_channels_not_saved"),
        }
    }
}

/// A missing or damaged file means the settings decide.
fn load(path: &Path) -> BTreeMap<String, u8> {
    std::fs::read(path)
        .ok()
        .and_then(|raw| serde_json::from_slice(&raw).ok())
        .unwrap_or_default()
}
