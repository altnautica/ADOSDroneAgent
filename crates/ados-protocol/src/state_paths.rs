//! Persistent agent state files shared by several services.
//!
//! Hand-written sibling of the generated [`crate::paths`] registry, which covers
//! the run directory only. A file here lives in the durable state dir and has
//! one environment override, read the same way as `ADOS_RUN_DIR`: an unset or
//! empty value means the default.

use std::path::PathBuf;

/// The MAVLink router's parameter cache when `ADOS_PARAMS_JSON` is unset or empty.
pub const PARAMS_JSON_DEFAULT: &str = "/var/lib/ados/params.json";

/// Environment variable relocating the parameter cache.
pub const PARAMS_JSON_ENV: &str = "ADOS_PARAMS_JSON";

/// The parameter cache `ados-mavlink-router` persists and the control front
/// reads: `ADOS_PARAMS_JSON` when set and non-empty, else
/// [`PARAMS_JSON_DEFAULT`]. Both sides call this, so a relocated state dir
/// moves the writer and the reader together.
pub fn params_json() -> PathBuf {
    std::env::var_os(PARAMS_JSON_ENV)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(PARAMS_JSON_DEFAULT))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One test owns the variable: the env is process-wide and tests run in parallel.
    #[test]
    fn params_json_honours_the_override_and_treats_empty_as_unset() {
        let saved = std::env::var_os(PARAMS_JSON_ENV);

        std::env::remove_var(PARAMS_JSON_ENV);
        assert_eq!(params_json(), PathBuf::from(PARAMS_JSON_DEFAULT));

        std::env::set_var(PARAMS_JSON_ENV, "");
        assert_eq!(params_json(), PathBuf::from(PARAMS_JSON_DEFAULT));

        std::env::set_var(PARAMS_JSON_ENV, "/tmp/ados-test/params.json");
        assert_eq!(params_json(), PathBuf::from("/tmp/ados-test/params.json"));

        match saved {
            Some(v) => std::env::set_var(PARAMS_JSON_ENV, v),
            None => std::env::remove_var(PARAMS_JSON_ENV),
        }
    }
}
