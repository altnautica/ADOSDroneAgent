//! Camera sources: which are a ribbon camera and at which index; which are a
//! network URL, whether one is well formed, and how one is shown without its
//! login.

use std::borrow::Cow;

use ados_protocol::source_probe::SourceAddr;

/// The schemes a network camera source may use.
pub const NETWORK_SCHEMES: [&str; 4] = ["rtsp://", "rtsps://", "http://", "https://"];

/// What replaces the login part of a URL in anything that is shown or stored.
const REDACTED: &str = "***@";

/// True when a source string is a network capture URL, as opposed to a local
/// device path, a device hint or a `framebus://` id. Surrounding whitespace is
/// ignored.
pub fn is_network_url(source: &str) -> bool {
    let s = source.trim();
    NETWORK_SCHEMES.iter().any(|p| s.starts_with(p))
}

/// The camera index of a ribbon camera source: `csi` is camera 0, `csi:<n>`
/// camera `n`. `None` for any other source.
pub fn csi_camera_index(source: &str) -> Option<u32> {
    let rest = source.trim().strip_prefix("csi")?;
    if rest.is_empty() {
        return Some(0);
    }
    let digits = rest.strip_prefix(':')?;
    let numeric = !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit());
    numeric.then(|| digits.parse().ok())?
}

/// Check that `url` is a usable network camera URL: a known scheme, a host, a
/// numeric port when one is given, and no whitespace or control characters.
/// A login, a query string and percent escapes are all allowed. The error
/// never quotes the URL, which may carry a password.
pub fn check_network_url(url: &str) -> Result<(), &'static str> {
    if !is_network_url(url) {
        return Err("a network camera URL starts with rtsp://, rtsps://, http:// or https://");
    }
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("a network camera URL cannot contain whitespace or control characters");
    }
    if SourceAddr::from_url(url).is_none() {
        return Err("a network camera URL needs a host and, when it names a port, a numeric one");
    }
    Ok(())
}

/// `text` with the login of every URL in it replaced by `***`. Works on a bare
/// URL and on a log line that quotes one.
pub fn redact_userinfo(text: &str) -> Cow<'_, str> {
    let mut out = String::new();
    let mut copied = 0;
    let mut from = 0;
    while let Some(found) = text[from..].find("://") {
        let start = from + found + "://".len();
        let token = text[start..]
            .split(char::is_whitespace)
            .next()
            .unwrap_or("");
        let authority_len = token.find(['/', '?', '#']).unwrap_or(token.len());
        let authority = &token[..authority_len];
        let at = authority.rfind('@').or_else(|| {
            // `user:pa/ss@host`: an unescaped `/` in the password ends the
            // authority early, at something that is not a port.
            let (_, port) = authority.rsplit_once(':')?;
            let is_port = authority.ends_with(']') || port.bytes().all(|b| b.is_ascii_digit());
            if is_port {
                None
            } else {
                token.rfind('@')
            }
        });
        from = match at {
            Some(at) => {
                out.push_str(&text[copied..start]);
                out.push_str(REDACTED);
                copied = start + at + 1;
                copied
            }
            None => start + authority_len,
        };
    }
    if copied == 0 {
        return Cow::Borrowed(text);
    }
    out.push_str(&text[copied..]);
    Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ribbon_camera_source_names_its_index() {
        for (source, index) in [
            ("csi", Some(0)),
            (" csi:1 ", Some(1)),
            ("csi:", None),
            ("csi:+1", None),
            ("csi1", None),
            ("csi:main", None),
            ("usb", None),
            ("/dev/video0", None),
        ] {
            assert_eq!(csi_camera_index(source), index, "{source:?}");
        }
    }

    #[test]
    fn a_camera_url_with_a_login_and_a_query_is_accepted() {
        for url in [
            "rtsp://192.168.1.50:554/live",
            "rtsp://user:pass@cam.local/stream?channel=1&subtype=0",
            "rtsps://user:p%40ss@192.168.1.50:322/s",
            "http://[fe80::1]:8080/mjpeg",
            "https://cam.local",
        ] {
            assert_eq!(check_network_url(url), Ok(()), "{url}");
        }
    }

    #[test]
    fn a_malformed_camera_url_is_refused() {
        for url in [
            "",
            "udp://192.168.1.50:5600",
            "/dev/video0",
            "rtsp://",
            "rtsp:///live",
            "rtsp://user:pass@/live",
            "rtsp://:554/live",
            "rtsp://cam.local:port/live",
            "rtsp://cam.local/li ve",
            "rtsp://cam.local/live\n",
            "rtsp://cam.local/\u{7}live",
            "rtsp://cam.local/\0",
            " rtsp://cam.local/live",
        ] {
            assert!(check_network_url(url).is_err(), "{url:?}");
        }
    }

    #[test]
    fn a_login_is_redacted_wherever_the_url_appears() {
        for (text, want) in [
            (
                "rtsp://user:pass@cam.local:554/live?x=1",
                "rtsp://***@cam.local:554/live?x=1",
            ),
            ("rtsp://user@cam.local/live", "rtsp://***@cam.local/live"),
            ("rtsp://u:p@ss:w0rd@10.0.0.5/s", "rtsp://***@10.0.0.5/s"),
            ("rtsp://user:pa/ss@cam.local/s", "rtsp://***@cam.local/s"),
            (
                "Error opening input file rtsp://user:pass@cam.local/live.",
                "Error opening input file rtsp://***@cam.local/live.",
            ),
            (
                "rtsp://a:b@one/x and http://c:d@two/y",
                "rtsp://***@one/x and http://***@two/y",
            ),
        ] {
            assert_eq!(redact_userinfo(text), want, "{text}");
        }
    }

    #[test]
    fn text_without_a_login_is_returned_as_is() {
        for text in [
            "rtsp://cam.local:554/live",
            "http://cam.local/@front/live",
            "http://[fe80::1]:8080/mjpeg",
            "[rtsp @ 0x55] method DESCRIBE failed: 404 Not Found",
            "/dev/video0",
            "",
        ] {
            assert!(
                matches!(redact_userinfo(text), Cow::Borrowed(t) if t == text),
                "{text}"
            );
        }
    }
}
