//! Versioned TOML configuration and platform-aware lookup.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};

/// The current on-disk configuration schema version.
pub const CONFIG_VERSION: u32 = 1;

/// The application configuration loaded by the CLI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AppConfig {
    /// Schema version used to support future migrations.
    pub config_version: u32,
    /// User-facing language: Vietnamese (`vi`) or English (`en`).
    pub language: Language,
    /// Requested resource profile. Actual fit is checked by later benchmarks.
    pub profile: ResourceProfile,
    /// Structured application logging settings.
    pub logging: LoggingConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            config_version: CONFIG_VERSION,
            language: Language::default(),
            profile: ResourceProfile::default(),
            logging: LoggingConfig::default(),
        }
    }
}

impl AppConfig {
    /// Validate values that are not fully constrained by Serde's enums.
    pub fn validate(&self) -> Result<()> {
        if self.config_version != CONFIG_VERSION {
            bail!(
                "unsupported config_version {}; this build supports version {}",
                self.config_version,
                CONFIG_VERSION
            );
        }

        Ok(())
    }

    /// Serialize this configuration as readable TOML.
    pub fn to_toml(&self) -> Result<String> {
        self.validate()?;
        toml::to_string_pretty(self).context("failed to serialize WB Code configuration")
    }

    /// Save this configuration to `path`.
    ///
    /// Without `overwrite`, creation is atomic with respect to an existing
    /// file: `create_new` prevents accidentally replacing user data.
    pub fn save_to(&self, path: &Path, overwrite: bool) -> Result<()> {
        self.validate()?;
        let contents = self.to_toml()?;

        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            fs::create_dir_all(parent).with_context(|| {
                format!("failed to create config directory {}", parent.display())
            })?;
        }

        if overwrite {
            fs::write(path, contents)
                .with_context(|| format!("failed to write config file {}", path.display()))?;
            return Ok(());
        }

        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .with_context(|| {
                format!(
                    "cannot create {} because it may already exist; use --force to overwrite",
                    path.display()
                )
            })?;

        file.write_all(contents.as_bytes())
            .with_context(|| format!("failed to write config file {}", path.display()))?;

        Ok(())
    }
}

/// User-facing language.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    /// Vietnamese, the default language.
    #[default]
    Vi,
    /// English.
    En,
}

/// Resource target selected by the user.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ResourceProfile {
    /// Conservative profile targeting at most 3 GiB for the full application.
    #[default]
    Balanced,
    /// Higher-capacity profile targeting at most 4 GiB for the full application.
    Power,
}

impl ResourceProfile {
    /// Stable configuration/display spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Balanced => "balanced",
            Self::Power => "power",
        }
    }
}

/// Logging configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LoggingConfig {
    /// Maximum log level when `RUST_LOG` or `-v` is not supplied.
    pub level: LogLevel,
}

impl Default for LoggingConfig {
    fn default() -> Self {
        Self {
            level: LogLevel::Info,
        }
    }
}

/// Supported log levels.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    /// Trace-level diagnostics.
    Trace,
    /// Debug diagnostics.
    Debug,
    /// Informational messages.
    #[default]
    Info,
    /// Warnings.
    Warn,
    /// Errors only.
    Error,
}

impl LogLevel {
    /// Stable spelling accepted by tracing's environment filter.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Trace => "trace",
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
        }
    }
}

/// A configuration plus the file it was loaded from, if any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedConfig {
    /// The validated configuration.
    pub config: AppConfig,
    /// The selected file. `None` means built-in defaults.
    pub source: Option<PathBuf>,
}

/// Return the per-user configuration path, if the operating system exposes one.
pub fn user_config_path() -> Option<PathBuf> {
    ProjectDirs::from("com", "WhiteBlack", "WB Code")
        .map(|directories| directories.config_dir().join("wb.toml"))
}

/// Load configuration using explicit path, project-local path, user path, then defaults.
///
/// An explicit path is strict: if it does not exist or is invalid, loading fails
/// rather than silently substituting built-in defaults.
pub fn load_config(explicit_path: Option<&Path>) -> Result<LoadedConfig> {
    if let Some(path) = explicit_path {
        return load_from(path);
    }

    let local_path = std::env::current_dir()
        .context("failed to determine the current working directory")?
        .join("wb.toml");

    if local_path.exists() {
        return load_from(&local_path);
    }

    if let Some(path) = user_config_path()
        && path.exists()
    {
        return load_from(&path);
    }

    Ok(LoadedConfig {
        config: AppConfig::default(),
        source: None,
    })
}

fn load_from(path: &Path) -> Result<LoadedConfig> {
    let contents = fs::read_to_string(path)
        .with_context(|| format!("failed to read config file {}", path.display()))?;
    let config: AppConfig = toml::from_str(&contents)
        .with_context(|| format!("failed to parse config file {}", path.display()))?;
    config
        .validate()
        .with_context(|| format!("invalid config file {}", path.display()))?;

    Ok(LoadedConfig {
        config,
        source: Some(path.to_path_buf()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_file(label: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock should be after UNIX_EPOCH")
            .as_nanos();

        std::env::temp_dir().join(format!(
            "wb-code-{label}-{}-{nonce}.toml",
            std::process::id()
        ))
    }

    #[test]
    fn defaults_round_trip_through_toml() {
        let defaults = AppConfig::default();
        let encoded = defaults.to_toml().expect("default config should serialize");
        let decoded: AppConfig = toml::from_str(&encoded).expect("default config should parse");

        assert_eq!(decoded, defaults);
        assert!(encoded.contains("language = \"vi\""));
        assert!(encoded.contains("profile = \"balanced\""));
    }

    #[test]
    fn explicit_config_file_is_loaded_and_validated() {
        let path = unique_temp_file("valid");
        let config = AppConfig::default();
        config
            .save_to(&path, false)
            .expect("config file should be created");

        let loaded = load_config(Some(&path)).expect("config file should load");
        assert_eq!(loaded.config, config);
        assert_eq!(loaded.source.as_deref(), Some(path.as_path()));

        fs::remove_file(path).expect("temporary config should be removed");
    }

    #[test]
    fn unknown_fields_are_rejected() {
        let path = unique_temp_file("unknown");
        fs::write(
            &path,
            "config_version = 1\nlanguage = \"vi\"\nprofile = \"balanced\"\nunknown_option = true\n",
        )
        .expect("temporary config should be written");

        assert!(load_config(Some(&path)).is_err());
        fs::remove_file(path).expect("temporary config should be removed");
    }

    #[test]
    fn save_does_not_overwrite_without_explicit_permission() {
        let path = unique_temp_file("existing");
        fs::write(&path, "keep this data").expect("sentinel file should be written");

        assert!(AppConfig::default().save_to(&path, false).is_err());
        assert_eq!(
            fs::read_to_string(&path).expect("sentinel file should remain"),
            "keep this data"
        );

        fs::remove_file(path).expect("temporary file should be removed");
    }

    #[test]
    fn unsupported_schema_versions_are_rejected() {
        let config = AppConfig {
            config_version: CONFIG_VERSION + 1,
            ..AppConfig::default()
        };

        assert!(config.validate().is_err());
    }
}
