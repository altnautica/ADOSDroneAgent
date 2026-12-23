//! A plugin's declared config parameters (`gcs.contributes.parameters[]` and
//! `gcs.contributes.settings[].parameters[]` of the detail route's manifest)
//! turned into settings rows: kind from `schema`; words, unit, order and
//! conditions from `ui`; values from the live plugin config. The rows stand
//! under the titles of the `settings[]` sections `ui.group` names. Their
//! drawings are left out, because this is text.

use serde_json::{Map, Value};

use super::condition;
use crate::settings::row::{EditRow, Words};
use crate::settings::rows_view::Item;
use crate::settings::schema::{title_case, Kind};

/// One declared parameter.
#[derive(Debug, Clone, PartialEq)]
pub struct ParamDef {
    pub key: String,
    pub kind: Kind,
    pub default: Option<Value>,
    pub label: Option<String>,
    pub help: Option<String>,
    pub unit: Option<String>,
    /// The words of the choices: value and label.
    pub options: Vec<(Value, String)>,
    /// What applies while nothing is stored and there is no default.
    pub unset: Option<String>,
    /// Asked by a panel before the value is written; shown here as help.
    pub confirm: Option<String>,
    pub order: Option<f64>,
    /// Shown only while this holds.
    pub visible_if: Option<Value>,
    /// Editable only while this holds; `disabled_reason` says why not.
    pub enabled_if: Option<Value>,
    pub disabled_reason: Option<String>,
    /// Written through the plugin config route. Parameters bound elsewhere
    /// (the vision detector, an agent key) or drawn as model pickers are
    /// shown read-only.
    pub writable: bool,
    /// Heading the parameter stands under: its section's title, or the name
    /// of a group no section describes.
    pub section: Option<String>,
}

/// The edit kind a parameter schema describes.
pub fn schema_kind(schema: &Value) -> Kind {
    if let Some(values) = schema.get("enum").and_then(Value::as_array) {
        if !values.is_empty() {
            return Kind::Enum(values.clone());
        }
    }
    let num = |k: &str| schema.get(k).and_then(Value::as_f64);
    match schema.get("type").and_then(Value::as_str) {
        Some("boolean") => Kind::Bool,
        Some("integer") => Kind::Int {
            min: num("minimum").map(|v| v.ceil() as i64),
            max: num("maximum").map(|v| v.floor() as i64),
        },
        Some("number") => Kind::Num {
            min: num("minimum"),
            max: num("maximum"),
        },
        Some("string") => Kind::Str {
            pattern: schema
                .get("pattern")
                .and_then(Value::as_str)
                .map(str::to_string),
        },
        _ => Kind::Opaque,
    }
}

fn text(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_string)
}

fn parse_one(raw: &Value) -> Option<ParamDef> {
    let key = text(raw, "key")?;
    let schema = raw.get("schema").filter(|s| s.is_object())?;
    let ui = raw.get("ui").unwrap_or(&Value::Null);
    let binding = raw
        .get("binding")
        .and_then(Value::as_str)
        .unwrap_or("plugin.config");
    let widget = text(ui, "widget");
    let options: Vec<(Value, String)> = ui
        .get("options")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|o| Some((o.get("value")?.clone(), text(o, "label")?)))
        .collect();
    let mut kind = schema_kind(schema);
    // The choices of a small integer range are picked like an enum's.
    if matches!(kind, Kind::Int { .. }) && !options.is_empty() {
        kind = Kind::Enum(options.iter().map(|(v, _)| v.clone()).collect());
    }
    let writable = binding == "plugin.config"
        && !matches!(widget.as_deref(), Some("model" | "model_upload"))
        && kind != Kind::Opaque;
    Some(ParamDef {
        key,
        kind,
        default: schema.get("default").cloned(),
        label: text(ui, "label"),
        help: text(ui, "help"),
        unit: text(ui, "unit"),
        options,
        unset: text(ui, "unset"),
        confirm: text(ui, "confirm"),
        order: ui.get("order").and_then(Value::as_f64),
        visible_if: ui.get("visible_if").cloned(),
        enabled_if: ui.get("enabled_if").cloned(),
        disabled_reason: text(ui, "disabled_reason"),
        writable,
        section: text(ui, "group"),
    })
}

/// Every parameter a plugin detail body declares that applies on a node of
/// `profile` (empty while unknown: all of them), in the order of its settings
/// sections; a group no section describes comes after them.
pub fn defs(detail: &Value, profile: &str) -> Vec<ParamDef> {
    let Some(contrib) = crate::app::at(detail, "manifest.gcs.contributes") else {
        return Vec::new();
    };
    let list = |v: &Value, key: &str| -> Vec<Value> {
        v.get(key)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let mut sections = list(contrib, "settings");
    let order = |s: &Value| s.get("order").and_then(Value::as_f64).unwrap_or(100.0);
    sections.sort_by(|a, b| order(a).total_cmp(&order(b)));

    let mut out: Vec<ParamDef> = list(contrib, "parameters")
        .iter()
        .filter_map(parse_one)
        .collect();
    for s in &sections {
        for mut def in list(s, "parameters").iter().filter_map(parse_one) {
            def.section = text(s, "id");
            out.push(def);
        }
    }
    // A key declared twice keeps its first declaration.
    let mut known = Map::new();
    out.retain(|d| known.insert(d.key.clone(), Value::Null).is_none());

    let node = profile.replace('_', "-");
    let applies = |s: &Value| match s.get("profile").and_then(Value::as_array) {
        Some(on) if !node.is_empty() => on.iter().any(|p| p.as_str() == Some(node.as_str())),
        _ => true,
    };
    let mut placed: Vec<(usize, ParamDef)> = Vec::new();
    for mut def in out {
        def.visible_if = condition::usable(def.visible_if.as_ref(), &known);
        def.enabled_if = condition::usable(def.enabled_if.as_ref(), &known);
        let at = sections
            .iter()
            .position(|s| def.section.is_some() && text(s, "id") == def.section);
        match at {
            Some(i) if applies(&sections[i]) => {
                def.section = text(&sections[i], "title").or(def.section);
                placed.push((i, def));
            }
            Some(_) => {}
            None => placed.push((usize::MAX, def)),
        }
    }
    placed.sort_by_key(|(i, _)| *i);
    placed.into_iter().map(|(_, def)| def).collect()
}

/// The plugin's string for `text` (a locale key), else `text` itself.
pub fn localize(locale: Option<&Map<String, Value>>, text: &str) -> String {
    locale
        .and_then(|m| m.get(text))
        .and_then(Value::as_str)
        .unwrap_or(text)
        .to_string()
}

/// Whether `condition` holds, given the other parameters' current values.
fn holds(condition: Option<&Value>, all: &[ParamDef], values: &Map<String, Value>) -> bool {
    condition.is_none_or(|c| {
        condition::holds(c, &|key| {
            values.get(key).cloned().or_else(|| {
                all.iter()
                    .find(|d| d.key == key)
                    .and_then(|d| d.default.clone())
            })
        })
    })
}

/// The settings rows: visible parameters grouped under their section's
/// heading, ordered by `ui.order` inside it.
pub fn items(
    defs: &[ParamDef],
    values: &Map<String, Value>,
    locale: Option<&Map<String, Value>>,
) -> Vec<Item> {
    let mut groups: Vec<(Option<&str>, Vec<&ParamDef>)> = Vec::new();
    for d in defs
        .iter()
        .filter(|d| holds(d.visible_if.as_ref(), defs, values))
    {
        let heading = d.section.as_deref();
        match groups.iter_mut().find(|(k, _)| *k == heading) {
            Some((_, list)) => list.push(d),
            None => groups.push((heading, vec![d])),
        }
    }
    let mut out = Vec::new();
    for (heading, mut list) in groups {
        list.sort_by(|a, b| {
            a.order
                .unwrap_or(f64::MAX)
                .total_cmp(&b.order.unwrap_or(f64::MAX))
        });
        if let Some(h) = heading {
            out.push(Item::Header(localize(locale, h)));
        }
        for d in list {
            out.push(Item::Row(row(d, defs, values, locale)));
        }
    }
    out
}

/// The unit as written after a number.
fn unit_text(unit: &str) -> &str {
    match unit {
        "deg" => "°",
        "deg/s" => "°/s",
        "degC" => "°C",
        other => other,
    }
}

/// The editable row of one parameter.
pub fn row(
    def: &ParamDef,
    all: &[ParamDef],
    values: &Map<String, Value>,
    locale: Option<&Map<String, Value>>,
) -> EditRow {
    let words = |t: &Option<String>| t.as_deref().map(|t| localize(locale, t));
    let live = values.get(&def.key).filter(|v| !v.is_null()).cloned();
    let enabled = holds(def.enabled_if.as_ref(), all, values);
    let mut help: Vec<String> = words(&def.help).into_iter().collect();
    if live.is_none() {
        match (&def.default, words(&def.unset)) {
            (Some(_), _) => help.push("Default shown: nothing is stored on the drone".into()),
            (None, Some(unset)) => help.push(format!("Not set: {unset}")),
            (None, None) => {}
        }
    }
    if let Some(confirm) = words(&def.confirm) {
        help.push(format!("Before you change it: {confirm}"));
    }
    if !def.writable {
        help.push("Set from Mission Control: this control does not write the plugin config".into());
    } else if !enabled {
        help.extend(words(&def.disabled_reason));
    }
    EditRow {
        key: def.key.clone(),
        label: words(&def.label).unwrap_or_else(|| title_case(&def.key)),
        help: help.join(" · "),
        kind: def.kind.clone(),
        value: live.or_else(|| def.default.clone()),
        default: def.default.clone(),
        secret: false,
        nullable: false,
        read_only: !def.writable || !enabled,
        words: Words {
            unit: def.unit.as_deref().map(|u| unit_text(u).to_string()),
            options: def
                .options
                .iter()
                .map(|(v, label)| (v.clone(), localize(locale, label)))
                .collect(),
        },
    }
}

#[cfg(test)]
#[path = "params_tests.rs"]
mod tests;
