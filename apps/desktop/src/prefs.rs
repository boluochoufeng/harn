//! Stores desktop-only preferences independently of daemon data directories.

use crate::ui::HarnAppearance;
use serde::{Deserialize, Serialize};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;
use std::{fs, io};

/// Selects how to open local files and workspaces.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ExternalEditorPreference {
    /// Tries the user's environment before the system opener.
    #[default]
    Automatic,
    /// Uses a known editor CLI.
    Preset {
        /// Chooses the editor and its line syntax.
        preset: EditorPreset,
    },
    /// Parses an explicit program and argument template.
    Custom {
        /// Stores the exact user-entered command.
        #[serde(deserialize_with = "read_custom_command")]
        command: String,
    },
}

/// Identifies bundled command conventions for supported editors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum EditorPreset {
    /// Invokes the Visual Studio Code CLI.
    VsCode,
    /// Invokes the Cursor CLI.
    Cursor,
    /// Invokes the Zed CLI.
    Zed,
}

fn read_custom_command<'de, D: serde::Deserializer<'de>>(de: D) -> Result<String, D::Error> {
    let command = String::deserialize(de)?;
    crate::editor::validate_custom_command(&command).map_err(serde::de::Error::custom)?;
    Ok(command)
}

/// Defines the defaults and persisted settings for live windows.
#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DesktopPrefs {
    /// Selects both workbench and review colors.
    pub appearance: HarnAppearance,
    /// Chooses the editor independently of daemon configuration.
    pub external_editor: ExternalEditorPreference,
}

/// Disables persistence unless a user or isolated test path is configured.
#[derive(Default)]
pub(crate) struct PrefsStore(Option<PathBuf>);

impl PrefsStore {
    /// Resolves the per-user application configuration directory.
    pub(crate) fn system() -> Self {
        let folder = if cfg!(target_os = "macos") {
            "Harn"
        } else {
            "harn"
        };
        match dirs::config_dir() {
            Some(dir) => Self::at(dir.join(folder).join("preferences.json")),
            None => {
                tracing::warn!("No configuration directory for desktop preferences");
                Self::default()
            }
        }
    }

    /// Selects a file inside a dedicated application directory.
    pub(crate) fn at(path: PathBuf) -> Self {
        Self(Some(path))
    }

    /// Restores saved preferences or defaults when unavailable.
    pub(crate) fn load(&self) -> DesktopPrefs {
        let Some(path) = &self.0 else {
            return DesktopPrefs::default();
        };
        fs::read(path)
            .and_then(|bytes| serde_json::from_slice(&bytes).map_err(io::Error::other))
            .unwrap_or_else(|error| {
                if error.kind() != io::ErrorKind::NotFound {
                    tracing::warn!(%error, "Using default desktop preferences");
                }
                DesktopPrefs::default()
            })
    }

    /// Atomically replaces the private preferences file.
    ///
    /// # Errors
    ///
    /// Reports directory, serialization, write or rename failures.
    pub(crate) fn save(&self, prefs: &DesktopPrefs) -> io::Result<()> {
        let Some(path) = &self.0 else { return Ok(()) };
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("Missing preferences directory"))?;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)?;
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
        let tmp = parent.join(format!(".preferences-{}.tmp", uuid::Uuid::new_v4()));
        let file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&tmp)?;
        let result = (|| {
            serde_json::to_writer(&file, prefs)?;
            file.sync_all()?;
            fs::rename(&tmp, path)
        })();
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    //! Checks private atomic storage and fallback behavior.
    use super::*;

    #[test]
    fn editor_preferences_round_trip() {
        for external_editor in [
            ExternalEditorPreference::Automatic,
            ExternalEditorPreference::Preset {
                preset: EditorPreset::VsCode,
            },
            ExternalEditorPreference::Preset {
                preset: EditorPreset::Cursor,
            },
            ExternalEditorPreference::Preset {
                preset: EditorPreset::Zed,
            },
            ExternalEditorPreference::Custom {
                command: r#"code --goto "{path}:{line}""#.into(),
            },
        ] {
            let prefs = DesktopPrefs {
                appearance: HarnAppearance::Light,
                external_editor,
            };
            let encoded = serde_json::to_vec(&prefs).unwrap();
            let decoded: DesktopPrefs = serde_json::from_slice(&encoded).unwrap();
            assert_eq!(decoded.external_editor, prefs.external_editor);
        }
    }

    #[test]
    fn invalid_preferences_revert_the_whole_file() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        fs::create_dir(&dir).unwrap();
        let path = dir.join("preferences.json");
        let store = PrefsStore::at(path.clone());
        for bad in [
            None,
            Some(serde_json::json!({"kind":"unknown"})),
            Some(serde_json::json!({"kind":"preset","preset":"unknown"})),
            Some(serde_json::json!({"kind":"custom","command":42})),
            Some(serde_json::json!({"kind":"custom","command":"code '"})),
        ] {
            let mut value = serde_json::json!({"appearance": HarnAppearance::Light});
            if let Some(bad) = bad {
                value["external_editor"] = bad;
            }
            assert!(serde_json::from_value::<DesktopPrefs>(value.clone()).is_err());
            fs::write(&path, value.to_string()).unwrap();
            let prefs = store.load();
            assert_eq!(prefs.appearance, HarnAppearance::Dark);
            assert_eq!(prefs.external_editor, ExternalEditorPreference::Automatic);
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn private_round_trip_and_recovery() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let path = dir.join("preferences.json");
        let store = PrefsStore::at(path.clone());
        assert_eq!(store.load().appearance, HarnAppearance::Dark);
        store
            .save(&DesktopPrefs {
                appearance: HarnAppearance::Light,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(store.load().appearance, HarnAppearance::Light);
        assert_eq!(dir.metadata().unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        let old = fs::File::open(&path).unwrap();
        store.save(&DesktopPrefs::default()).unwrap();
        assert_eq!(
            serde_json::from_reader::<_, DesktopPrefs>(old)
                .unwrap()
                .appearance,
            HarnAppearance::Light
        );
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::write(path, "{bad").unwrap();
        assert_eq!(store.load().appearance, HarnAppearance::Dark);
        fs::remove_dir_all(dir).unwrap();
    }
}
