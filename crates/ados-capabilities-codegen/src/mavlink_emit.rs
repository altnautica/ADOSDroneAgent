//! MAVLink wire tables. Reads the vendored dialect XML
//! (`vendor/mavlink-definitions/`), computes the CRC_EXTRA seed and the base
//! and extended payload lengths of every message named in
//! `mavlink-wire.toml`, and emits one table each for Rust, Python and the
//! Mission Control TypeScript framer. The Android app generates its codecs
//! from its own copy of the XML, which [`definition_files`] keeps identical to
//! the vendored one.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;
use serde::Deserialize;

use crate::{esc, generated_header_for};

const SOURCE: &str = "vendor/mavlink-definitions";

/// `mavlink-wire.toml`: the dialect file and the messages to emit.
#[derive(Debug, Deserialize)]
pub(crate) struct WireList {
    pub(crate) dialect: String,
    pub(crate) messages: Vec<String>,
}

/// The wire constants of one message, as emitted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MessageWire {
    pub(crate) id: u32,
    pub(crate) name: String,
    pub(crate) crc_extra: u8,
    /// Payload length of the base fields: a MAVLink 1 payload, and the bytes
    /// CRC_EXTRA describes.
    pub(crate) min_len: u8,
    /// Payload length with every extension field: a full MAVLink 2 payload.
    pub(crate) max_len: u8,
}

#[derive(Debug)]
struct Field {
    ty: String,
    name: String,
    array_len: usize,
    extension: bool,
}

#[derive(Debug)]
struct XmlMessage {
    name: String,
    fields: Vec<Field>,
}

/// Size in bytes of one MAVLink primitive, or `None` for an unknown type.
fn type_size(ty: &str) -> Option<usize> {
    Some(match ty {
        "char" | "int8_t" | "uint8_t" | "uint8_t_mavlink_version" => 1,
        "int16_t" | "uint16_t" => 2,
        "int32_t" | "uint32_t" | "float" => 4,
        "int64_t" | "uint64_t" | "double" => 8,
        _ => return None,
    })
}

/// X.25 (CRC-16/MCRF4XX) accumulation, the MAVLink checksum.
fn x25(bytes: &[u8], mut crc: u16) -> u16 {
    for &b in bytes {
        let mut tmp = b ^ (crc as u8);
        tmp ^= tmp << 4;
        crc = (crc >> 8) ^ (u16::from(tmp) << 8) ^ (u16::from(tmp) << 3) ^ (u16::from(tmp) >> 4);
    }
    crc
}

fn attr(e: &BytesStart<'_>, key: &str, file: &str) -> Result<String, String> {
    let a = e
        .try_get_attribute(key)
        .map_err(|err| format!("{file}: attribute {key}: {err}"))?
        .ok_or_else(|| {
            format!(
                "{file}: <{}> without {key}",
                String::from_utf8_lossy(e.name().as_ref())
            )
        })?;
    a.unescape_value()
        .map(|v| v.into_owned())
        .map_err(|err| format!("{file}: attribute {key}: {err}"))
}

/// Parse a `type` attribute (`uint16_t`, `char[16]`) into base type and array
/// length (0 for a scalar).
fn parse_type(raw: &str, file: &str) -> Result<(String, usize), String> {
    let (base, array_len) = match raw.split_once('[') {
        Some((base, rest)) => {
            let n = rest
                .strip_suffix(']')
                .and_then(|n| n.parse::<usize>().ok())
                .ok_or_else(|| format!("{file}: unparseable field type {raw}"))?;
            (base, n)
        }
        None => (raw, 0),
    };
    if type_size(base).is_none() {
        return Err(format!("{file}: unknown field type {raw}"));
    }
    Ok((base.to_string(), array_len))
}

/// Read `file` from `dir` and every file it includes, collecting messages by id.
fn parse_dialect(
    dir: &Path,
    file: &str,
    seen: &mut HashSet<String>,
    out: &mut BTreeMap<u32, XmlMessage>,
) -> Result<(), String> {
    if !seen.insert(file.to_string()) {
        return Ok(());
    }
    let path = dir.join(file);
    let text =
        std::fs::read_to_string(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let mut reader = Reader::from_str(&text);
    let mut includes = Vec::new();
    let mut in_include = false;
    let mut current: Option<(u32, XmlMessage)> = None;
    let mut in_extensions = false;
    loop {
        let event = reader
            .read_event()
            .map_err(|e| format!("{file}: XML error at {}: {e}", reader.buffer_position()))?;
        match event {
            Event::Start(e) | Event::Empty(e) => match e.name().as_ref() {
                b"include" => in_include = true,
                b"message" => {
                    let id = attr(&e, "id", file)?
                        .parse::<u32>()
                        .map_err(|err| format!("{file}: message id: {err}"))?;
                    let name = attr(&e, "name", file)?;
                    current = Some((
                        id,
                        XmlMessage {
                            name,
                            fields: Vec::new(),
                        },
                    ));
                    in_extensions = false;
                }
                b"extensions" => in_extensions = true,
                b"field" => {
                    if let Some((_, msg)) = current.as_mut() {
                        let (ty, array_len) = parse_type(&attr(&e, "type", file)?, file)?;
                        msg.fields.push(Field {
                            ty,
                            name: attr(&e, "name", file)?,
                            array_len,
                            extension: in_extensions,
                        });
                    }
                }
                _ => {}
            },
            Event::Text(t) if in_include => {
                let name = t.decode().map_err(|e| format!("{file}: include: {e}"))?;
                let name = name.trim();
                if !name.is_empty() {
                    includes.push(name.to_string());
                }
            }
            Event::End(e) => match e.name().as_ref() {
                b"include" => in_include = false,
                b"message" => {
                    if let Some((id, msg)) = current.take() {
                        if let Some(prev) = out.get(&id) {
                            return Err(format!(
                                "{file}: message id {id} ({}) already defined as {}",
                                msg.name, prev.name
                            ));
                        }
                        out.insert(id, msg);
                    }
                }
                _ => {}
            },
            Event::Eof => break,
            _ => {}
        }
    }
    for inc in includes {
        parse_dialect(dir, &inc, seen, out)?;
    }
    Ok(())
}

/// CRC_EXTRA and payload lengths of one message, per the MAVLink v2 rule:
/// base fields in wire order (stable sort by type size, largest first), the
/// X.25 over the name and each field's type and name (and array length),
/// folded to one byte. Extension fields add length but not CRC.
fn wire_of(id: u32, msg: &XmlMessage) -> Result<MessageWire, String> {
    let mut base: Vec<&Field> = msg.fields.iter().filter(|f| !f.extension).collect();
    base.sort_by_key(|f| std::cmp::Reverse(type_size(&f.ty).unwrap_or(0)));
    let mut crc = x25(format!("{} ", msg.name).as_bytes(), 0xFFFF);
    for f in &base {
        let ty = if f.ty == "uint8_t_mavlink_version" {
            "uint8_t"
        } else {
            f.ty.as_str()
        };
        crc = x25(format!("{ty} ").as_bytes(), crc);
        crc = x25(format!("{} ", f.name).as_bytes(), crc);
        if f.array_len > 0 {
            crc = x25(&[f.array_len as u8], crc);
        }
    }
    let size = |f: &Field| type_size(&f.ty).unwrap_or(0) * f.array_len.max(1);
    let min_len: usize = base.iter().map(|f| size(f)).sum();
    let max_len: usize = msg.fields.iter().map(size).sum();
    let to_u8 = |n: usize| {
        u8::try_from(n).map_err(|_| format!("{} payload length {n} exceeds 255", msg.name))
    };
    Ok(MessageWire {
        id,
        name: msg.name.clone(),
        crc_extra: (crc & 0xFF) as u8 ^ (crc >> 8) as u8,
        min_len: to_u8(min_len)?,
        max_len: to_u8(max_len)?,
    })
}

/// The wire table for `list`, sorted by id. Errors name every message the
/// dialect does not define.
pub(crate) fn wire_table(defs_dir: &Path, list: &WireList) -> Result<Vec<MessageWire>, String> {
    let mut all = BTreeMap::new();
    parse_dialect(defs_dir, &list.dialect, &mut HashSet::new(), &mut all)?;
    let by_name: BTreeMap<&str, u32> = all.iter().map(|(id, m)| (m.name.as_str(), *id)).collect();
    let mut missing = Vec::new();
    let mut ids = Vec::new();
    for name in &list.messages {
        match by_name.get(name.as_str()) {
            Some(id) => ids.push(*id),
            None => missing.push(name.as_str()),
        }
    }
    if !missing.is_empty() {
        return Err(format!(
            "mavlink-wire.toml names messages {} does not define: {}",
            list.dialect,
            missing.join(", ")
        ));
    }
    ids.sort_unstable();
    if let Some(w) = ids.windows(2).find(|w| w[0] == w[1]) {
        return Err(format!("mavlink-wire.toml lists {} twice", all[&w[0]].name));
    }
    ids.iter().map(|id| wire_of(*id, &all[id])).collect()
}

/// Every file of the vendored definitions except its README, sorted by name:
/// the XML and the upstream `COPYING`, for byte copies into other repos.
pub(crate) fn definition_files(defs_dir: &Path) -> Result<Vec<(String, String)>, String> {
    let entries =
        std::fs::read_dir(defs_dir).map_err(|e| format!("read {}: {e}", defs_dir.display()))?;
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| format!("read {}: {e}", defs_dir.display()))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == "README.md" || !entry.path().is_file() {
            continue;
        }
        let text = std::fs::read_to_string(entry.path())
            .map_err(|e| format!("read {}: {e}", entry.path().display()))?;
        files.push((name, text));
    }
    files.sort();
    Ok(files)
}

fn header(dialect: &str) -> String {
    generated_header_for(&format!("mavlink-wire.toml and {SOURCE}/{dialect}"))
}

pub(crate) fn emit_rust(dialect: &str, table: &[MessageWire]) -> String {
    let mut out = format!("// @generated by {}\n", header(dialect));
    out.push_str(
        "//! MAVLink wire constants: the CRC_EXTRA seed and the base and extended\n\
         //! payload lengths of every message the agent and its clients frame without\n\
         //! the full dialect codec. Read from the vendored MAVLink XML; the message\n\
         //! list is `mavlink-wire.toml`. Regenerate with\n\
         //! `cargo run -p ados-capabilities-codegen`.\n\n",
    );
    out.push_str(
        "/// The wire constants of one dialect message.\n\
         #[derive(Debug, Clone, Copy, PartialEq, Eq)]\n\
         pub struct MessageWire {\n    \
             /// Message id.\n    pub id: u32,\n    \
             /// Message name in the dialect.\n    pub name: &'static str,\n    \
             /// The seed the X.25 checksum folds in last.\n    pub crc_extra: u8,\n    \
             /// Payload length of the base fields (a MAVLink 1 payload).\n    pub min_len: u8,\n    \
             /// Payload length with every extension field (a full MAVLink 2 payload).\n    pub max_len: u8,\n\
         }\n\n",
    );
    out.push_str(
        "/// One constant per message, named as in the dialect.\n#[rustfmt::skip]\npub mod msg {\n    use super::MessageWire;\n\n",
    );
    for m in table {
        out.push_str(&format!(
            "    /// `{name}` ({id}).\n    pub const {name}: MessageWire = MessageWire {{ id: {id}, name: \"{name}\", crc_extra: {crc}, min_len: {min}, max_len: {max} }};\n",
            name = esc(&m.name),
            id = m.id,
            crc = m.crc_extra,
            min = m.min_len,
            max = m.max_len,
        ));
    }
    out.push_str(
        "}\n\n/// Every message in the table, sorted by id.\n#[rustfmt::skip]\npub const MESSAGES: &[MessageWire] = &[\n",
    );
    for m in table {
        out.push_str(&format!("    msg::{},\n", m.name));
    }
    out.push_str(
        "];\n\n\
         /// The wire constants of `id`, or `None` for a message outside the table.\n\
         #[must_use]\n\
         pub fn message_wire(id: u32) -> Option<&'static MessageWire> {\n    \
             MESSAGES\n        .binary_search_by_key(&id, |m| m.id)\n        .ok()\n        .map(|i| &MESSAGES[i])\n\
         }\n",
    );
    out
}

pub(crate) fn emit_python(dialect: &str, table: &[MessageWire]) -> String {
    let mut out = format!("# @generated by {}\n", header(dialect));
    out.push_str(
        "\"\"\"MAVLink wire constants (data only).\n\n\
         The CRC_EXTRA seed and the base and extended payload lengths of every\n\
         message the agent frames without a dialect codec, read from the vendored\n\
         MAVLink XML. The message list is crates/ados-protocol/mavlink-wire.toml.\n\"\"\"\n\n",
    );
    out.push_str(
        "from __future__ import annotations\n\nfrom typing import Final, NamedTuple\n\n\n",
    );
    out.push_str(
        "class MessageWire(NamedTuple):\n    \
             \"\"\"The wire constants of one dialect message.\"\"\"\n\n    \
             id: int\n    name: str\n    crc_extra: int\n    \
             min_len: int\n    \"\"\"Payload length of the base fields (a MAVLink 1 payload).\"\"\"\n    \
             max_len: int\n    \"\"\"Payload length with every extension field (a full MAVLink 2 payload).\"\"\"\n\n\n",
    );
    out.push_str("MESSAGES: Final[dict[int, MessageWire]] = {\n");
    for m in table {
        out.push_str(&format!(
            "    {id}: MessageWire({id}, \"{name}\", {crc}, {min}, {max}),\n",
            id = m.id,
            name = esc(&m.name),
            crc = m.crc_extra,
            min = m.min_len,
            max = m.max_len,
        ));
    }
    out.push_str("}\n");
    out
}

pub(crate) fn emit_ts(dialect: &str, table: &[MessageWire]) -> String {
    let mut out = format!("// @generated by {}\n", header(dialect));
    out.push_str(
        "/**\n * MAVLink wire constants read from the vendored MAVLink XML message\n\
         * definitions. A message missing here has no CRC_EXTRA, so the parser\n\
         * cannot verify its checksum and drops it. To add one, list it in the\n\
         * agent's `crates/ados-protocol/mavlink-wire.toml` and run the codegen.\n */\n\n",
    );
    out.push_str("/** Per-message CRC_EXTRA seed. */\nexport const CRC_EXTRA: ReadonlyMap<number, number> = new Map([\n");
    for m in table {
        out.push_str(&format!("  [{}, {}], // {}\n", m.id, m.crc_extra, m.name));
    }
    out.push_str(
        "]);\n\n/**\n * Full payload length of each message, extensions included. The parser\n\
         * zero-restores a trimmed payload up to this size and never keeps bytes past it.\n */\n\
         export const PAYLOAD_LENGTHS: ReadonlyMap<number, number> = new Map([\n",
    );
    for m in table {
        out.push_str(&format!("  [{}, {}], // {}\n", m.id, m.max_len, m.name));
    }
    out.push_str("]);\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vendored() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../vendor/mavlink-definitions")
    }

    fn list(names: &[&str]) -> WireList {
        WireList {
            dialect: "ardupilotmega.xml".into(),
            messages: names.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn reference_messages_match_the_published_constants() {
        let t = wire_table(
            &vendored(),
            &list(&["ODOMETRY", "HEARTBEAT", "ATTITUDE", "VISION_POSITION_DELTA"]),
        )
        .unwrap();
        let got: Vec<_> = t
            .iter()
            .map(|m| (m.id, m.crc_extra, m.min_len, m.max_len))
            .collect();
        // HEARTBEAT and ATTITUDE from the MAVLink spec; ODOMETRY has 3 extension
        // bytes; VISION_POSITION_DELTA comes from the ardupilotmega include.
        assert_eq!(
            got,
            vec![
                (0, 50, 9, 9),
                (30, 39, 28, 28),
                (331, 91, 230, 233),
                (11011, 106, 44, 44)
            ]
        );
    }

    #[test]
    fn unknown_and_duplicate_names_are_errors() {
        let err = wire_table(&vendored(), &list(&["HEARTBEAT", "NOT_A_MESSAGE"])).unwrap_err();
        assert!(err.contains("NOT_A_MESSAGE"), "{err}");
        let err = wire_table(&vendored(), &list(&["HEARTBEAT", "HEARTBEAT"])).unwrap_err();
        assert!(err.contains("twice"), "{err}");
    }

    #[test]
    fn definition_files_skip_the_readme() {
        let files = definition_files(&vendored()).unwrap();
        let names: Vec<_> = files.iter().map(|(n, _)| n.as_str()).collect();
        assert!(names.contains(&"COPYING") && names.contains(&"ardupilotmega.xml"));
        assert!(!names.contains(&"README.md"));
    }
}
