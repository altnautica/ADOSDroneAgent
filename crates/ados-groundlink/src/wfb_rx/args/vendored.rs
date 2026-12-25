//! How the vendored `wfb_rx` reads a command line, so the argument builders are
//! checked against the program they are for. An option it does not know makes it
//! exit, and a value it does not take becomes a capture interface.

use std::collections::BTreeMap;

/// The option string `main` in `vendor/wfb-ng/src/rx.cpp` hands to `getopt`: a
/// letter followed by `:` takes a value.
const RX_OPTIONS: &str = "K:fa:c:u:U:p:l:i:e:R:s:";

/// A parsed `wfb_rx` command line.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct RxCommand {
    /// Every option given, with its value (empty for a bare flag).
    pub(crate) options: BTreeMap<char, String>,
    /// What is left over: the interfaces it captures on.
    pub(crate) interfaces: Vec<String>,
}

impl RxCommand {
    pub(crate) fn parse(args: &[String]) -> Self {
        let mut options = BTreeMap::new();
        let mut interfaces = Vec::new();
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let Some(letter) = arg.strip_prefix('-') else {
                interfaces.push(arg.clone());
                continue;
            };
            let at = RX_OPTIONS
                .find(letter)
                .filter(|_| letter.len() == 1 && letter != ":")
                .unwrap_or_else(|| panic!("wfb_rx has no option {arg}"));
            let value = if RX_OPTIONS[at + 1..].starts_with(':') {
                args.next()
                    .unwrap_or_else(|| panic!("{arg} needs a value"))
                    .clone()
            } else {
                String::new()
            };
            options.insert(letter.chars().next().unwrap(), value);
        }
        Self {
            options,
            interfaces,
        }
    }

    pub(crate) fn value(&self, option: char) -> Option<&str> {
        self.options.get(&option).map(String::as_str)
    }
}

/// The copy above is the vendored source's own string. The source is a
/// submodule, so a checkout without it has nothing to compare.
#[test]
fn the_option_string_is_the_vendored_one() {
    let source =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../vendor/wfb-ng/src/rx.cpp");
    let Ok(text) = std::fs::read_to_string(source) else {
        return;
    };
    assert!(text.contains(&format!("getopt(argc, argv, \"{RX_OPTIONS}\")")));
}
