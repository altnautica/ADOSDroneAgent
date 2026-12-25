//! A PNG of the panel read straight from its framebuffer, for when the display
//! service has no recent frame of its own.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::PathBuf;

/// The driver the panels bind when `display.conf` does not name one.
pub(crate) const DEFAULT_PANEL_DRIVER: &str = "fb_ili9486";

/// The framebuffer devices and what the kernel says about each.
pub(super) struct Framebuffers {
    pub dev: PathBuf,
    pub graphics: PathBuf,
}

impl Default for Framebuffers {
    fn default() -> Self {
        Self {
            dev: PathBuf::from("/dev"),
            graphics: PathBuf::from("/sys/class/graphics"),
        }
    }
}

impl Framebuffers {
    /// The panel's frame, or `None` when no panel is bound or its format is
    /// not one a panel driver uses.
    pub fn png(&self, conf: &BTreeMap<String, String>) -> Option<Vec<u8>> {
        let fb = self.bound(conf)?;
        let (width, height, bits) = self.geometry(&fb)?;
        let pixels = width as usize * height as usize;
        let mut raw = vec![0u8; pixels * (bits / 8)];
        std::fs::File::open(self.dev.join(&fb))
            .and_then(|mut f| f.read_exact(&mut raw))
            .ok()?;
        encode(&to_rgb888(raw, bits), width, height)
    }

    /// The framebuffer the panel's driver is bound to. The configured one when
    /// it is, else any other: with no HDMI output the panel takes `fb0`
    /// instead of `fb1`.
    fn bound(&self, conf: &BTreeMap<String, String>) -> Option<String> {
        let driver = conf
            .get("framebuffer_name_expected")
            .filter(|d| !d.is_empty())
            .map_or(DEFAULT_PANEL_DRIVER, String::as_str);
        let configured = conf
            .get("framebuffer_path")
            .and_then(|p| p.rsplit('/').next())
            .map(str::to_string);
        let mut listed: Vec<String> = std::fs::read_dir(&self.graphics)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("fb"))
            .collect();
        listed.sort_unstable();
        configured.into_iter().chain(listed).find(|fb| {
            self.dev.join(fb).exists() && self.attr(fb, "name").is_some_and(|n| n.contains(driver))
        })
    }

    fn attr(&self, fb: &str, name: &str) -> Option<String> {
        let text = std::fs::read_to_string(self.graphics.join(fb).join(name)).ok()?;
        Some(text.trim().to_string())
    }

    /// Width, height and bits per pixel, when it is a depth whose byte order is
    /// known.
    fn geometry(&self, fb: &str) -> Option<(u32, u32, usize)> {
        let size = self.attr(fb, "virtual_size")?;
        let (width, height) = size.split_once(',')?;
        let (width, height) = (width.parse().ok()?, height.parse().ok()?);
        let bits: usize = self.attr(fb, "bits_per_pixel")?.parse().ok()?;
        (width > 0 && height > 0 && matches!(bits, 16 | 24 | 32)).then_some((width, height, bits))
    }
}

/// RGB565 little-endian, RGB24 as it is, or 32-bit B,G,R,X.
fn to_rgb888(raw: Vec<u8>, bits: usize) -> Vec<u8> {
    match bits {
        24 => raw,
        16 => raw
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|px| {
                let v = u16::from_le_bytes(*px);
                let (r, g, b) = ((v >> 11) as u8, ((v >> 5) & 0x3F) as u8, (v & 0x1F) as u8);
                [
                    (r << 3) | (r >> 2),
                    (g << 2) | (g >> 4),
                    (b << 3) | (b >> 2),
                ]
            })
            .collect(),
        _ => raw
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|px| [px[2], px[1], px[0]])
            .collect(),
    }
}

fn encode(rgb: &[u8], width: u32, height: u32) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, width, height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header().ok()?.write_image_data(rgb).ok()?;
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 2x1 panel on `fb0`, holding `raw` at `bits` per pixel.
    fn panel(bits: usize, raw: &[u8]) -> (tempfile::TempDir, Framebuffers) {
        let dir = tempfile::tempdir().unwrap();
        let fbs = Framebuffers {
            dev: dir.path().join("dev"),
            graphics: dir.path().join("graphics"),
        };
        std::fs::create_dir_all(&fbs.dev).unwrap();
        std::fs::write(fbs.dev.join("fb0"), raw).unwrap();
        let sys = fbs.graphics.join("fb0");
        std::fs::create_dir_all(&sys).unwrap();
        std::fs::write(sys.join("name"), "fb_ili9486\n").unwrap();
        std::fs::write(sys.join("virtual_size"), "2,1\n").unwrap();
        std::fs::write(sys.join("bits_per_pixel"), format!("{bits}\n")).unwrap();
        (dir, fbs)
    }

    fn pixels(png: &[u8]) -> Vec<u8> {
        let mut reader = png::Decoder::new(png).read_info().unwrap();
        let mut out = vec![0; reader.output_buffer_size()];
        let info = reader.next_frame(&mut out).unwrap();
        assert_eq!((info.width, info.height), (2, 1));
        out.truncate(info.buffer_size());
        out
    }

    #[test]
    fn every_panel_depth_decodes_to_the_same_colours() {
        let red_blue = [255, 0, 0, 0, 0, 255];
        let conf = BTreeMap::new();
        for (bits, raw) in [
            (24, vec![255, 0, 0, 0, 0, 255]),
            (16, vec![0x00, 0xF8, 0x1F, 0x00]),
            (32, vec![0, 0, 255, 0, 255, 0, 0, 0]),
        ] {
            let (_dir, fbs) = panel(bits, &raw);
            assert_eq!(pixels(&fbs.png(&conf).unwrap()), red_blue, "{bits} bpp");
        }
    }

    #[test]
    fn a_short_read_or_an_unknown_depth_is_no_frame() {
        let conf = BTreeMap::new();
        let (_dir, short) = panel(24, &[1, 2, 3]);
        assert!(short.png(&conf).is_none());
        let (_dir, depth) = panel(8, &[1, 2]);
        assert!(depth.png(&conf).is_none());
    }

    #[test]
    fn the_panel_is_found_where_the_kernel_put_it() {
        let (_dir, fbs) = panel(24, &[0; 6]);
        // The installer expected fb1; without an HDMI output it is fb0.
        let mut conf = BTreeMap::from([("framebuffer_path".to_string(), "/dev/fb1".to_string())]);
        assert_eq!(fbs.bound(&conf).as_deref(), Some("fb0"));
        conf.insert("framebuffer_name_expected".into(), "fb_st7789v".into());
        assert_eq!(fbs.bound(&conf), None);
    }
}
