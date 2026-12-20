//! XDG config file: `$XDG_CONFIG_HOME/periscope/periscope.toml`
//! (env-first; `~/.config` when `XDG_CONFIG_HOME` is unset or
//! empty), overridable by `--config <path>` or `$PERISCOPE_CONFIG`.
//!
//! Precedence for every setting: explicit flag/env override >
//! config file > compiled-in default. A missing file is not an
//! error — the compiled-in defaults apply, exactly the behaviour
//! the server had before the file existed. A present file that
//! cannot be parsed, or that carries an unknown key or a
//! wrongly-typed or out-of-bounds value, is a startup error
//! (fail closed): a config the operator wrote must never be
//! silently half-read.

use std::path::{Path, PathBuf};

/// The env var naming an explicit config file path.
pub const CONFIG_ENV: &str = "PERISCOPE_CONFIG";

/// Compiled-in default duplex buffer between the era guard and
/// the SDK service (the value the server ran with before the
/// config file existed).
pub const DEFAULT_DUPLEX_BUFFER_BYTES: usize = 1024 * 1024;

/// Compiled-in default editor binary.
pub const DEFAULT_NVIM_BIN: &str = "nvim";

/// Bounds: config values are operator input, so the numeric
/// setting carries an explicit sane range.
const DUPLEX_BUFFER_BYTES_MIN: usize = 1024;
const DUPLEX_BUFFER_BYTES_MAX: usize = 64 * 1024 * 1024;

/// The server's behaviour settings, resolved from the config
/// file over the compiled-in defaults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// Workspace root. `None` keeps the historical default:
    /// the process working directory.
    pub workspace: Option<PathBuf>,
    /// Editor socket to attach to instead of spawning.
    /// `None` = spawn a broker editor.
    pub attach_socket: Option<PathBuf>,
    /// Editor binary. `None` = `"nvim"`.
    pub nvim_bin: Option<PathBuf>,
    /// Duplex buffer between the era guard and the SDK service.
    pub duplex_buffer_bytes: usize,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            workspace: None,
            attach_socket: None,
            nvim_bin: None,
            duplex_buffer_bytes: DEFAULT_DUPLEX_BUFFER_BYTES,
        }
    }
}

/// The config home: `$XDG_CONFIG_HOME` when set and non-empty,
/// else `$HOME/.config`, else a relative `.config` (the same
/// shape as the fathom resolver).
pub fn config_home(xdg: Option<std::ffi::OsString>, home: Option<std::ffi::OsString>) -> PathBuf {
    if let Some(xdg) = xdg {
        if !xdg.is_empty() {
            return PathBuf::from(xdg);
        }
    }
    if let Some(home) = home {
        if !home.is_empty() {
            return PathBuf::from(home).join(".config");
        }
    }
    PathBuf::from(".config")
}

/// The default config file path: `$PERISCOPE_CONFIG` when set
/// and non-empty, else `<config home>/periscope/periscope.toml`.
pub fn default_config_path() -> PathBuf {
    if let Some(path) = std::env::var_os(CONFIG_ENV) {
        if !path.is_empty() {
            return PathBuf::from(path);
        }
    }
    config_home(
        std::env::var_os("XDG_CONFIG_HOME"),
        std::env::var_os("HOME"),
    )
    .join("periscope")
    .join("periscope.toml")
}

fn get_string(table: &toml::Table, key: &str) -> Result<Option<String>, String> {
    match table.get(key) {
        None => Ok(None),
        Some(toml::Value::String(value)) => Ok(Some(value.clone())),
        Some(other) => Err(format!(
            "config key `{key}` must be a string, got {other:?}"
        )),
    }
}

fn get_u64(table: &toml::Table, key: &str) -> Result<Option<u64>, String> {
    match table.get(key) {
        None => Ok(None),
        Some(toml::Value::Integer(value)) if *value >= 0 => Ok(Some(*value as u64)),
        Some(other) => Err(format!(
            "config key `{key}` must be a non-negative integer, got {other:?}"
        )),
    }
}

impl Config {
    /// Load the config at `path`. A missing file yields the
    /// compiled-in defaults; any other read or parse failure is
    /// an error naming the path.
    pub fn load(path: &Path) -> Result<Config, String> {
        let contents = match std::fs::read_to_string(path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Config::default());
            }
            Err(error) => {
                return Err(format!("cannot read config at {}: {error}", path.display()));
            }
        };
        Config::parse(&contents).map_err(|error| format!("config at {}: {error}", path.display()))
    }

    /// Parse config file contents. Unknown keys are refused:
    /// the file's schema is exactly the keys read here.
    pub fn parse(contents: &str) -> Result<Config, String> {
        let table: toml::Table = contents
            .parse()
            .map_err(|error| format!("unparseable TOML: {error}"))?;
        const KNOWN_KEYS: [&str; 4] = [
            "workspace",
            "attach_socket",
            "nvim_bin",
            "duplex_buffer_bytes",
        ];
        for key in table.keys() {
            if !KNOWN_KEYS.contains(&key.as_str()) {
                return Err(format!("unknown config key `{key}`"));
            }
        }
        let mut config = Config::default();
        if let Some(value) = get_string(&table, "workspace")? {
            config.workspace = Some(PathBuf::from(value));
        }
        if let Some(value) = get_string(&table, "attach_socket")? {
            config.attach_socket = Some(PathBuf::from(value));
        }
        if let Some(value) = get_string(&table, "nvim_bin")? {
            config.nvim_bin = Some(PathBuf::from(value));
        }
        if let Some(value) = get_u64(&table, "duplex_buffer_bytes")? {
            let value = usize::try_from(value)
                .map_err(|_| "config key `duplex_buffer_bytes` is too large".to_string())?;
            if !(DUPLEX_BUFFER_BYTES_MIN..=DUPLEX_BUFFER_BYTES_MAX).contains(&value) {
                return Err(format!(
                    "config key `duplex_buffer_bytes` out of bounds ({DUPLEX_BUFFER_BYTES_MIN}..={DUPLEX_BUFFER_BYTES_MAX}): {value}"
                ));
            }
            config.duplex_buffer_bytes = value;
        }
        Ok(config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    #[test]
    fn config_home_prefers_xdg() {
        let home = config_home(
            Some(OsString::from("/xdg")),
            Some(OsString::from("/home/u")),
        );
        assert_eq!(home, PathBuf::from("/xdg"));
    }

    #[test]
    fn config_home_falls_back_to_home_dot_config() {
        let home = config_home(None, Some(OsString::from("/home/u")));
        assert_eq!(home, PathBuf::from("/home/u/.config"));
        let home = config_home(Some(OsString::new()), Some(OsString::from("/home/u")));
        assert_eq!(home, PathBuf::from("/home/u/.config"));
    }

    #[test]
    fn config_home_relative_fallback() {
        assert_eq!(config_home(None, None), PathBuf::from(".config"));
    }

    #[test]
    fn parse_empty_is_defaults() {
        assert_eq!(Config::parse("").unwrap(), Config::default());
    }

    #[test]
    fn parse_full_seed() {
        let config = Config::parse(
            "workspace = \"/work\"\nattach_socket = \"/tmp/nvim.sock\"\nnvim_bin = \"/usr/bin/nvim\"\nduplex_buffer_bytes = 2097152\n",
        )
        .unwrap();
        assert_eq!(config.workspace, Some(PathBuf::from("/work")));
        assert_eq!(config.attach_socket, Some(PathBuf::from("/tmp/nvim.sock")));
        assert_eq!(config.nvim_bin, Some(PathBuf::from("/usr/bin/nvim")));
        assert_eq!(config.duplex_buffer_bytes, 2097152);
    }

    #[test]
    fn parse_rejects_unknown_key() {
        assert!(Config::parse("bogus = 1\n").is_err());
    }

    #[test]
    fn parse_rejects_wrong_type_and_out_of_bounds() {
        assert!(Config::parse("nvim_bin = 3\n").is_err());
        assert!(Config::parse("duplex_buffer_bytes = 16\n").is_err());
    }

    #[test]
    fn load_missing_file_is_defaults() {
        let config = Config::load(Path::new("/nonexistent/periscope.toml")).unwrap();
        assert_eq!(config, Config::default());
    }
}
