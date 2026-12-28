//! Selecting the detector the vision engine runs: which installed file a model
//! id means, and the config that makes the engine run it.
//!
//! An `.rknn` or `.hef` file does not name its classes, so the selection writes what the
//! registry (or the upload catalog) says about it: the output head, the input
//! size and the class names. What the previous selection wrote about its model
//! is cleared first; the detector's tuning (rate, threads, priority) stays.

use std::path::Path;

use serde_json::{Map, Value};
use serde_norway::{Mapping, Value as Yaml};

use ados_config::store::{section, section_path, update_config};

use crate::types::{select_variant, strings};
use crate::{id_text, list_custom, stem_and_suffix, ModelEnv, ModelInfo};

/// Model file extensions a vision backend runs.
const MODEL_SUFFIXES: [&str; 4] = ["rknn", "onnx", "tflite", "hef"];

/// The `vision.detector` keys that describe one model, as opposed to how the
/// detector is run.
const MODEL_KEYS: [&str; 6] = [
    "head",
    "input_width",
    "input_height",
    "class_labels",
    "crop_model_path",
    "crop_input_size",
];

/// An installed model file and what is known about it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DetectorChoice {
    pub model_id: String,
    pub model_path: String,
    /// The runtime its registry or catalog entry names (`rknn`, `onnx`, ...).
    pub runtime: Option<String>,
    /// The output head (`yolo8`, `yolo5`, `yolox`), when named.
    pub head: Option<String>,
    /// The input width and height, when named.
    pub input: Option<(u32, u32)>,
    pub labels: Vec<String>,
}

/// `<width>x<height>`, both positive.
fn parse_size(text: &str) -> Option<(u32, u32)> {
    let (w, h) = text.split_once('x')?;
    let (w, h) = (w.trim().parse().ok()?, h.trim().parse().ok()?);
    (w > 0 && h > 0).then_some((w, h))
}

fn text(m: &Map<String, Value>, key: &str) -> Option<String> {
    m.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

impl DetectorChoice {
    /// A file nothing is known about beyond its name.
    fn bare(model_id: &str, path: &Path) -> Self {
        Self {
            model_id: model_id.to_string(),
            model_path: path.to_string_lossy().into_owned(),
            ..Self::default()
        }
    }

    fn from_variant(id: &str, model: &ModelInfo, v: &Map<String, Value>, path: &Path) -> Self {
        Self {
            runtime: text(v, "runtime"),
            head: text(v, "head"),
            input: text(v, "input_size").as_deref().and_then(parse_size),
            labels: strings(v, "classes").unwrap_or_else(|| model.classes.clone()),
            ..Self::bare(id, path)
        }
    }

    /// From an upload's catalog entry (the operator's metadata).
    fn from_upload(id: &str, entry: &Map<String, Value>, path: &Path) -> Self {
        let side = |key: &str| {
            entry
                .get(key)
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .filter(|v| *v > 0)
        };
        Self {
            runtime: text(entry, "runtime"),
            head: text(entry, "head"),
            input: side("input_w").zip(side("input_h")),
            labels: strings(entry, "classes").unwrap_or_default(),
            ..Self::bare(id, path)
        }
    }

    /// Write this model into `vision.detector`, replacing what described the
    /// previous one.
    fn write_into(&self, root: &mut Mapping) {
        let detector = section_path(root, &["vision", "detector"]);
        for key in MODEL_KEYS {
            detector.remove(key);
        }
        detector.insert("model_id".into(), self.model_id.as_str().into());
        detector.insert("model_path".into(), self.model_path.as_str().into());
        if let Some(head) = &self.head {
            detector.insert("head".into(), head.as_str().into());
        }
        if let Some((w, h)) = self.input {
            detector.insert("input_width".into(), w.into());
            detector.insert("input_height".into(), h.into());
        }
        if !self.labels.is_empty() {
            let labels = self.labels.iter().map(|s| Yaml::from(s.as_str())).collect();
            detector.insert("class_labels".into(), Yaml::Sequence(labels));
        }
    }
}

/// The variant's file in the models dir, when it is there.
fn variant_file(env: &ModelEnv, v: &Map<String, Value>) -> Option<std::path::PathBuf> {
    let path = env.models_dir.join(text(v, "filename")?);
    path.is_file().then_some(path)
}

/// The installed file model `id` means, with what is known about it: an
/// upload by its id; a registry model by its id, taking the installed variant
/// this board runs; a registry variant by its file's stem; else a file named
/// `<id>.<ext>`, or `<id>-<board>.<ext>` as a plugin's model is stored.
/// `None` when no such file is installed.
pub(crate) fn resolve(env: &ModelEnv, registry: &[ModelInfo], id: &str) -> Option<DetectorChoice> {
    let upload = list_custom(&env.models_dir)
        .into_iter()
        .find(|e| e.get("id").map(id_text).as_deref() == Some(id));
    if let Some(Value::Object(entry)) = &upload {
        if let Some(path) = variant_file(env, entry) {
            return Some(DetectorChoice::from_upload(id, entry, &path));
        }
    }
    if let Some(model) = registry.iter().find(|m| m.id == id) {
        let mut on_disk = model.clone();
        on_disk.variants.retain(|v| {
            v.as_object()
                .is_some_and(|v| variant_file(env, v).is_some())
        });
        let picked = select_variant(
            &on_disk,
            env.runtimes().as_deref(),
            env.platform(),
            env.npu_tops,
        );
        if let Some(v) = picked {
            let path = variant_file(env, &v)?;
            return Some(DetectorChoice::from_variant(id, model, &v, &path));
        }
    }
    for model in registry {
        for v in model.variant_objects().filter(|v| names_file(v, id)) {
            if let Some(path) = variant_file(env, v) {
                return Some(DetectorChoice::from_variant(id, model, v, &path));
            }
        }
    }
    let name = installed_file(&env.models_dir, id)?;
    Some(DetectorChoice::bare(id, &env.models_dir.join(name)))
}

/// Whether the variant's file has the stem `id`.
fn names_file(v: &Map<String, Value>, id: &str) -> bool {
    text(v, "filename")
        .as_deref()
        .and_then(stem_and_suffix)
        .is_some_and(|(stem, _)| stem == id)
}

/// The file in `dir` named `<id>.<ext>`, else the first `<id>-<suffix>.<ext>`
/// in name order. Only extensions a backend runs count.
fn installed_file(dir: &Path, id: &str) -> Option<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .filter(|e| e.path().is_file())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| {
            stem_and_suffix(n)
                .is_some_and(|(_, ext)| MODEL_SUFFIXES.iter().any(|s| ext.eq_ignore_ascii_case(s)))
        })
        .collect();
    names.sort();
    let stem = |n: &String| stem_and_suffix(n).map_or("", |(s, _)| s).to_string();
    let prefix = format!("{id}-");
    names
        .iter()
        .find(|n| stem(n) == id)
        .or_else(|| names.iter().find(|n| stem(n).starts_with(&prefix)))
        .cloned()
}

/// Why a detector was not selected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectError {
    /// The registry says the model is not a detector; its task.
    NotADetector(String),
    /// No file of the model is installed.
    NotInstalled,
    /// The config could not be written.
    Config(String),
}

/// A selected detector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selected {
    pub choice: DetectorChoice,
    /// The video pipeline's frame tap was turned on for the engine, so the
    /// video service has to restart too.
    pub tap_enabled: bool,
}

/// Make model `id` the detector the engine runs: resolve it to an installed
/// file (or take the caller's `path` for a sideloaded one) and write
/// `vision.detector` and `vision.enabled` into `config`.
pub fn select_detector(
    env: &ModelEnv,
    registry: &[ModelInfo],
    config: &Path,
    id: &str,
    path: Option<&str>,
) -> Result<Selected, SelectError> {
    let owner = registry
        .iter()
        .find(|m| m.id == id || m.variant_objects().any(|v| names_file(v, id)));
    if let Some(m) = owner.filter(|m| !m.task.is_empty() && m.task != "detection") {
        return Err(SelectError::NotADetector(m.task.clone()));
    }
    let resolved = resolve(env, registry, id);
    let choice = match path {
        Some(p) => resolved
            .filter(|c| c.model_path == p)
            .unwrap_or_else(|| DetectorChoice::bare(id, Path::new(p))),
        None => resolved.ok_or(SelectError::NotInstalled)?,
    };
    let write = update_config(config, |root| {
        choice.write_into(root);
        Ok(enable_vision(root))
    })
    .map_err(|e| SelectError::Config(e.to_string()))?;
    Ok(Selected {
        choice,
        tap_enabled: write.value,
    })
}

/// Turn vision on in the config document: `vision.enabled`, and the video
/// pipeline's frame tap (`video.vision.enabled`) the engine reads the flight
/// camera from. The tap is left alone when the config already sets it, or when
/// the engine captures a camera itself. Returns whether the tap was turned on.
pub fn enable_vision(root: &mut Mapping) -> bool {
    section(root, "vision").insert("enabled".into(), true.into());
    let captures = root
        .get("cameras")
        .and_then(Yaml::as_sequence)
        .is_some_and(|cams| {
            cams.iter()
                .any(|c| c.get("capture").and_then(Yaml::as_bool) == Some(true))
        });
    let tap_set = root
        .get("video")
        .and_then(|v| v.get("vision"))
        .and_then(|v| v.get("enabled"))
        .is_some();
    if captures || tap_set {
        return false;
    }
    section_path(root, &["video", "vision"]).insert("enabled".into(), true.into());
    true
}

#[cfg(test)]
#[path = "select_tests.rs"]
mod tests;
