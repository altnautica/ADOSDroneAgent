//! The name a drone takes when it joins a fleet still carrying its image's.

/// Hostnames an operating-system image ships with. Twenty drones flashed from
/// one image all answer to the same one.
const IMAGE_HOSTNAMES: &[&str] = &[
    "",
    "ados",
    "armbian",
    "debian",
    "localhost",
    "localhost.localdomain",
    "radxa",
    "raspberrypi",
    "ubuntu",
];

/// Whether `name` is an image's own hostname rather than one somebody chose.
pub fn is_image_hostname(name: &str) -> bool {
    let name = name.trim();
    IMAGE_HOSTNAMES
        .iter()
        .any(|image| image.eq_ignore_ascii_case(name))
}

/// `ados-<last four letters or digits of the device id>`, or `None` for an id
/// with fewer than four.
pub fn default_hostname(device_id: &str) -> Option<String> {
    let id: Vec<char> = device_id
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    let tail = id.len().checked_sub(4)?;
    Some(format!("ados-{}", id[tail..].iter().collect::<String>()))
}

/// `hosts` (the body of `/etc/hosts`) with its `127.0.1.1` line naming `name`;
/// the line is added when there is none. Without it a renamed host cannot
/// resolve itself.
pub fn rewrite_hosts_body(hosts: &str, name: &str) -> String {
    let own = format!("127.0.1.1\t{name}");
    let mut found = false;
    let mut lines: Vec<&str> = hosts
        .lines()
        .map(|line| {
            if line.split_whitespace().next() == Some("127.0.1.1") {
                found = true;
                own.as_str()
            } else {
                line
            }
        })
        .collect();
    if !found {
        lines.push(&own);
    }
    let mut body = lines.join("\n");
    if !found || hosts.ends_with('\n') {
        body.push('\n');
    }
    body
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hosts_line_is_replaced_or_added() {
        assert_eq!(
            rewrite_hosts_body(
                "127.0.0.1\tlocalhost\n127.0.1.1\traspberrypi\n",
                "ados-00ab"
            ),
            "127.0.0.1\tlocalhost\n127.0.1.1\tados-00ab\n"
        );
        assert_eq!(
            rewrite_hosts_body("127.0.0.1\tlocalhost", "ados-00ab"),
            "127.0.0.1\tlocalhost\n127.0.1.1\tados-00ab\n"
        );
    }

    #[test]
    fn only_an_image_name_is_replaced() {
        for image in ["raspberrypi", "RaspberryPi\n", "localhost", ""] {
            assert!(is_image_hostname(image), "{image:?}");
        }
        for chosen in ["ados-12ab", "field-drone", "raspberrypi-2"] {
            assert!(!is_image_hostname(chosen), "{chosen:?}");
        }
    }

    #[test]
    fn the_default_is_a_valid_host_label() {
        assert_eq!(default_hostname("9F31-00AB").as_deref(), Some("ados-00ab"));
        assert_eq!(default_hostname("drone-00-1").as_deref(), Some("ados-e001"));
        assert_eq!(default_hostname("a-1"), None);
    }
}
