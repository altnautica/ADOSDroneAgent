//! What a V4L2 capture node offers: its formats, sizes and frame rates, read
//! from `v4l2-ctl --list-formats-ext -d <node>` (the `VIDIOC_ENUM_FMT` /
//! `ENUM_FRAMESIZES` / `ENUM_FRAMEINTERVALS` walk).
//!
//! One [`CameraFormat`] per format and size. `fourcc` is the lowercase fourcc
//! with trailing spaces dropped, `MJPG` reading as `mjpeg` (the name the
//! encoders key on). A stepwise or continuous size range is reported at its
//! largest size and an interval range at its highest rate. A format the driver
//! lists without sizes is one entry at 0x0. `fps` is highest first, empty when
//! the driver reports no intervals.

use serde::{Deserialize, Serialize};

/// One offered (format, size) pair and its frame rates, fastest first.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CameraFormat {
    pub fourcc: String,
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
    #[serde(default)]
    pub fps: Vec<f64>,
}

/// The capability name of a V4L2 fourcc (`'MJPG'` -> `mjpeg`).
pub fn fourcc_name(code: &str) -> String {
    let name = code.trim_end().to_lowercase();
    if name == "mjpg" {
        "mjpeg".into()
    } else {
        name
    }
}

/// `[N]: 'FOURCC'` (1 to 4 characters between the quotes).
fn format_line(line: &str) -> Option<&str> {
    let rest = line.trim_start().strip_prefix('[')?;
    let close = rest.find(']')?;
    let (digits, rest) = rest.split_at(close);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let rest = rest[1..]
        .strip_prefix(':')?
        .trim_start()
        .strip_prefix('\'')?;
    let end = rest.find('\'')?;
    let code = &rest[..end];
    (1..=4).contains(&code.chars().count()).then_some(code)
}

/// `W`x`H` at the start of `s`, and the rest after it.
fn dims(s: &str) -> Option<((u32, u32), &str)> {
    let digits = |s: &str| s.bytes().take_while(u8::is_ascii_digit).count();
    let w_len = digits(s);
    let after_w = s[w_len..].strip_prefix('x')?;
    let h_len = digits(after_w);
    if w_len == 0 || h_len == 0 {
        return None;
    }
    let w = s[..w_len].parse().ok()?;
    let h = after_w[..h_len].parse().ok()?;
    Some(((w, h), &after_w[h_len..]))
}

/// `Size: Discrete|Stepwise|Continuous W x H [- W x H]`, at the largest size.
fn size_line(line: &str) -> Option<(u32, u32)> {
    let rest = line.trim_start().strip_prefix("Size:")?.trim_start();
    let rest = ["Discrete", "Stepwise", "Continuous"]
        .iter()
        .find_map(|k| rest.strip_prefix(k))?;
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let (first, rest) = dims(rest.trim_start())?;
    let range_end = rest
        .trim_start()
        .strip_prefix('-')
        .and_then(|r| dims(r.trim_start()))
        .map(|(d, _)| d);
    Some(range_end.unwrap_or(first))
}

/// `Interval: … (A[-B] fps)`, at the highest rate.
fn interval_line(line: &str) -> Option<f64> {
    let rest = line.trim_start().strip_prefix("Interval:")?;
    // The last parenthesis that holds a rate wins, as a greedy `.*\(` would.
    rest.match_indices('(').rev().find_map(|(i, _)| {
        let inner = &rest[i + 1..];
        let num = |s: &str| {
            s.bytes()
                .take_while(|b| b.is_ascii_digit() || *b == b'.')
                .count()
        };
        let a_len = num(inner);
        if a_len == 0 {
            return None;
        }
        let a = &inner[..a_len];
        let mut tail = &inner[a_len..];
        let mut b = None;
        if let Some(r) = tail.trim_start().strip_prefix('-') {
            let r = r.trim_start();
            let b_len = num(r);
            if b_len > 0 {
                b = Some(&r[..b_len]);
                tail = &r[b_len..];
            }
        }
        tail.trim_start().strip_prefix("fps)")?;
        b.unwrap_or(a).parse().ok()
    })
}

/// Parse `v4l2-ctl --list-formats-ext` output into format entries.
pub fn parse_list_formats_ext(text: &str) -> Vec<CameraFormat> {
    let mut entries: Vec<CameraFormat> = Vec::new();
    let mut fourcc: Option<String> = None;
    let mut sized = false;
    // Index of the entry the next interval line belongs to.
    let mut current: Option<usize> = None;
    let sizeless = |fourcc: &str| CameraFormat {
        fourcc: fourcc.to_string(),
        ..Default::default()
    };
    for line in text.lines() {
        if let Some(code) = format_line(line) {
            if let Some(f) = fourcc.as_deref().filter(|_| !sized) {
                entries.push(sizeless(f));
            }
            fourcc = Some(fourcc_name(code));
            sized = false;
            current = None;
            continue;
        }
        if let (Some((width, height)), Some(f)) = (size_line(line), fourcc.as_deref()) {
            entries.push(CameraFormat {
                fourcc: f.to_string(),
                width,
                height,
                fps: Vec::new(),
            });
            current = Some(entries.len() - 1);
            sized = true;
            continue;
        }
        if let (Some(fps), Some(i)) = (interval_line(line), current) {
            if fps > 0.0 && !entries[i].fps.contains(&fps) {
                entries[i].fps.push(fps);
            }
        }
    }
    if let Some(f) = fourcc.as_deref().filter(|_| !sized) {
        entries.push(sizeless(f));
    }
    for e in &mut entries {
        e.fps.sort_by(|a, b| b.total_cmp(a));
    }
    entries
}

/// The distinct fourcc names of `formats`, in the driver's order.
pub fn capabilities(formats: &[CameraFormat]) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    for f in formats {
        if !seen.contains(&f.fourcc) {
            seen.push(f.fourcc.clone());
        }
    }
    seen
}

/// The largest offered size and its highest rate, `(0, 0, 0.0)` if none.
pub fn best_mode(formats: &[CameraFormat]) -> (u32, u32, f64) {
    let mut best = (0u32, 0u32, 0.0f64);
    for f in formats {
        let fps = f.fps.first().copied().unwrap_or(0.0);
        let area = u64::from(f.width) * u64::from(f.height);
        let best_area = u64::from(best.0) * u64::from(best.1);
        if area > best_area || (area == best_area && fps > best.2) {
            best = (f.width, f.height, fps);
        }
    }
    best
}
