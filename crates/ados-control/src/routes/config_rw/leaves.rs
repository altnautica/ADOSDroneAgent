//! Several config leaves written as one by a route that owns them (the setup
//! sections), judged by the same field and cross-field rules as `PUT
//! /api/config`, with the same side effects.

use std::path::Path;

use ados_config::schema;
use ados_config::store::{section_path, update_config};
use serde_json::Value;
use serde_norway::{Mapping, Value as Yaml};

use super::effects::{run_side_effects, Recorded, Reply};
use super::refused_by;

/// One leaf to store: its dotted path and its value. `None` removes the key,
/// so the field reads as its default again.
pub(crate) type Leaf = (&'static str, Option<Value>);

/// Judge `leaves` together, store them in one write and run the side effects.
/// `Err` is why nothing was stored. A side effect that failed after the write
/// is logged; the value stands and applies on the service's next start.
pub(crate) async fn write_leaves(config_path: &Path, leaves: Vec<Leaf>) -> Result<(), String> {
    if leaves.is_empty() {
        return Ok(());
    }
    let path = config_path.to_path_buf();
    let recorded = Recorded::default();
    let record = recorded.clone();
    let failures = tokio::task::spawn_blocking(move || {
        store(&path, &leaves, &|program, args| record.note(program, args))
    })
    .await
    .map_err(|e| e.to_string())??;
    let body = Value::Null;
    recorded.run_into(Reply::Stored { body, failures }).await;
    Ok(())
}

fn store(
    config_path: &Path,
    leaves: &[Leaf],
    run: &dyn Fn(&str, &[&str]) -> bool,
) -> Result<Vec<String>, String> {
    let current = schema::effective(config_path)?;
    let mut next = current.clone();
    let mut judged: Vec<(&str, Option<Yaml>)> = Vec::with_capacity(leaves.len());
    for (key, value) in leaves {
        let field =
            schema::field(key.split('.')).ok_or_else(|| format!("{key} is not a config key"))?;
        let stored = value
            .as_ref()
            .map(|v| schema::validate(field, v))
            .transpose()
            .map_err(|reasons| format!("{key} {}", reasons.join("; ")))?;
        let effective = stored
            .clone()
            .or_else(|| schema::default_of(field))
            .unwrap_or(Value::Null);
        if let Some(slot) = key.split('.').try_fold(&mut next, |n, k| n.get_mut(k)) {
            *slot = effective;
        }
        let yaml = stored
            .map(serde_norway::to_value)
            .transpose()
            .map_err(|e| e.to_string())?;
        judged.push((key, yaml));
    }
    if let Some(rule) = refused_by(&current, &next) {
        return Err(rule.message.to_string());
    }
    let write = update_config(config_path, |root| {
        let before = root.clone();
        for (key, value) in &judged {
            put(root, key, value.as_ref());
        }
        Ok((before, root.clone()))
    })
    .map_err(|e| e.to_string())?;
    if !write.wrote {
        return Ok(Vec::new());
    }
    let (before, after) = write.value;
    Ok(run_side_effects(config_path, before, after, run))
}

fn put(root: &mut Mapping, key: &str, value: Option<&Yaml>) {
    let mut parents: Vec<&str> = key.split('.').collect();
    let last = parents.pop().unwrap_or_default();
    match value {
        Some(value) => {
            section_path(root, &parents).insert(Yaml::String(last.to_string()), value.clone());
        }
        None => {
            let section = parents
                .iter()
                .try_fold(root, |node, k| node.get_mut(*k)?.as_mapping_mut());
            if let Some(section) = section {
                section.remove(last);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn config(text: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        std::fs::write(&path, text).unwrap();
        (dir, path)
    }

    #[test]
    fn leaves_are_stored_together_and_the_rest_of_the_file_stands() {
        let (_dir, path) = config("agent:\n  name: rig\n  unknown_key: kept\n");
        let leaves = [
            ("ui.theme", Some(json!("light"))),
            ("logging.level", Some(json!("debug"))),
        ];
        store(&path, &leaves, &|_, _| true).unwrap();
        let doc = schema::read_document(&path).unwrap().unwrap();
        assert_eq!(doc["ui"]["theme"], "light");
        assert_eq!(doc["logging"]["level"], "debug");
        assert_eq!(doc["agent"]["unknown_key"], "kept");
    }

    #[test]
    fn a_value_the_field_refuses_stores_none_of_them() {
        let (_dir, path) = config("agent:\n  name: rig\n");
        let leaves = [
            ("ui.theme", Some(json!("light"))),
            ("video.wfb.mcs_index", Some(json!(99))),
        ];
        let err = store(&path, &leaves, &|_, _| true).unwrap_err();
        assert!(err.contains("video.wfb.mcs_index"), "{err}");
        assert!(!std::fs::read_to_string(&path).unwrap().contains("theme"));
    }

    #[test]
    fn removing_a_leaf_lets_the_cross_field_rule_pass() {
        // A drone profile with arbitration on is refused; dropping the key in
        // the same write is what makes the switch possible.
        let (_dir, path) =
            config("agent:\n  profile: ground_station\nmavlink:\n  injector_arbitration: true\n");
        let profile = ("agent.profile", Some(json!("drone")));
        assert!(store(&path, std::slice::from_ref(&profile), &|_, _| true).is_err());
        let leaves = [profile, ("mavlink.injector_arbitration", None)];
        store(&path, &leaves, &|_, _| true).unwrap();
        let doc = schema::read_document(&path).unwrap().unwrap();
        assert_eq!(doc["agent"]["profile"], "drone");
        assert!(doc["mavlink"].get("injector_arbitration").is_none());
    }
}
