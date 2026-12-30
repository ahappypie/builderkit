//! Authoritative installation preferences and observed installation status.
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    error::Error,
    fs,
    path::{Path, PathBuf},
};

const API_VERSION: &str = "kit.watershed.technology/v1alpha1";
const KIND: &str = "Installation";
type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Installation {
    pub api_version: String,
    pub kind: String,
    pub spec: Spec,
    #[serde(default)]
    pub status: Status,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Spec {
    pub platform: String,
    pub users: BTreeMap<String, User>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct User {
    pub full_name: String,
    pub email: String,
    pub home_directory: PathBuf,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Status {
    pub managed: bool,
    pub bundle_version: Option<String>,
    pub cli_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wsl: Option<WslStatus>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WslStatus {
    pub distribution: String,
    pub image_version: String,
    pub requested_bundle_version: String,
    pub stage: WslStage,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum WslStage {
    RegistrationPending,
    Registered,
    BootstrapConfigured,
    DefaultUserPending,
    Complete,
    Uninstalled,
}

impl Installation {
    pub fn new(username: String, user: User) -> Self {
        Self {
            api_version: API_VERSION.to_owned(),
            kind: KIND.to_owned(),
            spec: Spec {
                platform: "darwin".to_owned(),
                users: BTreeMap::from([(username, user)]),
            },
            status: Status::default(),
        }
    }

    pub fn new_windows(username: String, user: User) -> Self {
        let mut manifest = Self::new(username, user);
        "windows".clone_into(&mut manifest.spec.platform);
        manifest
    }

    pub fn path(root: &Path) -> PathBuf {
        root.join("installation.yaml")
    }

    pub fn parse(contents: &str) -> Result<Self> {
        // Dispatch on the envelope before interpreting this API version's fields.
        let value: serde_yaml_ng::Value = serde_yaml_ng::from_str(contents)?;
        if value
            .get("apiVersion")
            .and_then(serde_yaml_ng::Value::as_str)
            != Some(API_VERSION)
            || value.get("kind").and_then(serde_yaml_ng::Value::as_str) != Some(KIND)
        {
            return Err("unsupported installation apiVersion or kind".into());
        }
        let manifest: Self = serde_yaml_ng::from_value(value)?;
        manifest.validate()?;
        Ok(manifest)
    }

    pub fn validate(&self) -> Result<()> {
        if self.api_version != API_VERSION || self.kind != KIND {
            return Err("unsupported installation apiVersion or kind".into());
        }
        if !matches!(self.spec.platform.as_str(), "darwin" | "windows")
            || self.spec.users.len() != 1
        {
            return Err("installations require a supported platform and exactly one user".into());
        }
        let (name, user) = self.spec.users.first_key_value().ok_or("missing user")?;
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            || user.full_name.trim().is_empty()
            || user.email.trim().is_empty()
            || (self.spec.platform == "darwin" && !user.home_directory.is_absolute())
        {
            return Err("invalid installation user or home directory".into());
        }
        if self.spec.platform == "windows" {
            validate_linux_username(name)?;
            if user.home_directory.to_str() != Some(format!("/home/{name}").as_str()) {
                return Err(
                    "Windows installations require Linux homeDirectory /home/<username>".into(),
                );
            }
        } else if self.status.wsl.is_some() {
            return Err("Darwin installation status must not contain WSL state".into());
        }
        if let Some(wsl) = &self.status.wsl {
            crate::release::validate_version(&wsl.requested_bundle_version)?;
            if wsl.distribution != crate::windows::DISTRO || wsl.image_version.is_empty() {
                return Err("invalid WSL installation status".into());
            }
        }
        if let Some(version) = &self.status.bundle_version {
            crate::release::validate_version(version)?;
        }
        Ok(())
    }

    pub fn load(root: &Path) -> Result<Option<Self>> {
        match fs::read_to_string(Self::path(root)) {
            Ok(contents) => Self::parse(&contents).map(Some),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    pub fn save(&self, root: &Path) -> Result<()> {
        self.validate()?;
        fs::create_dir_all(root)?;
        crate::write_atomically(
            &Self::path(root),
            serde_yaml_ng::to_string(self)?.as_bytes(),
        )
    }

    pub fn render_settings(&self) -> Result<String> {
        self.validate()?;
        let (username, user) = self.spec.users.first_key_value().ok_or("missing user")?;
        let quote = crate::escape_nix_string;
        Ok(format!(
            "# BEGIN BUILDER-KIT USER SETTINGS\n      builderKit = {{\n        settingsSchemaVersion = 1;\n        user = {{\n          username = \"{}\";\n          homeDirectory = \"{}\";\n          fullName = \"{}\";\n          email = \"{}\";\n        }};\n      }};\n      # END BUILDER-KIT USER SETTINGS",
            quote(username),
            quote(
                user.home_directory
                    .to_str()
                    .ok_or("home directory must be UTF-8")?
            ),
            quote(&user.full_name),
            quote(&user.email)
        ))
    }
}

pub fn validate_linux_username(name: &str) -> Result<()> {
    let valid = !name.is_empty()
        && name.len() <= 32
        && name
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b == b'_')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
        && !name.starts_with("nixbld")
        && !name.starts_with("systemd-")
        && ![
            "root",
            "nixos",
            "nobody",
            "daemon",
            "bin",
            "sys",
            "sync",
            "games",
            "man",
            "lp",
            "mail",
            "news",
            "uucp",
            "proxy",
            "www-data",
            "backup",
            "list",
            "irc",
            "gnats",
            "sshd",
            "messagebus",
            "nscd",
            "polkituser",
        ]
        .contains(&name);
    if !valid {
        return Err("choose a Linux username of 1–32 lowercase letters, digits, underscores or hyphens, starting with a letter or underscore; system/bootstrap names are reserved".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample() -> Installation {
        Installation::new(
            "student".into(),
            User {
                full_name: "Student".into(),
                email: "student@example.com".into(),
                home_directory: "/Users/student".into(),
            },
        )
    }
    #[test]
    fn yaml_round_trip_and_defaults() {
        let manifest = sample();
        let text = serde_yaml_ng::to_string(&manifest).unwrap();
        let loaded = Installation::parse(&text).unwrap();
        assert_eq!(
            loaded.render_settings().unwrap(),
            manifest.render_settings().unwrap()
        );
        assert!(!loaded.status.managed);
        assert!(loaded.status.bundle_version.is_none());
    }
    #[test]
    fn save_writes_yaml_manifest_not_legacy_json() {
        let directory = tempfile::tempdir().unwrap();
        sample().save(directory.path()).unwrap();
        let contents = fs::read_to_string(directory.path().join("installation.yaml")).unwrap();
        assert!(contents.contains("apiVersion: kit.watershed.technology/v1alpha1"));
        assert!(Installation::load(directory.path()).unwrap().is_some());
        assert!(!directory.path().join("state/installation.json").exists());
    }

    #[test]
    fn rejects_unknown_api_kind_and_fields() {
        let text = serde_yaml_ng::to_string(&sample()).unwrap();
        assert!(
            Installation::parse(&text.replace(API_VERSION, "kit.watershed.technology/v99"))
                .is_err()
        );
        assert!(Installation::parse(&text.replace("kind: Installation", "kind: Other")).is_err());
        assert!(Installation::parse(&format!("{text}\nunexpected: true\n")).is_err());
    }
    #[test]
    fn preferences_drive_rendering_and_escape_interpolation() {
        let mut manifest = sample();
        manifest.spec.users.get_mut("student").unwrap().full_name =
            "${builtins.abort \"no\"}".into();
        let rendered = manifest.render_settings().unwrap();
        assert!(!rendered.contains("git.defaultBranch"));
        assert!(!rendered.contains("hostName"));
        assert!(rendered.contains("\\${builtins.abort"));
    }
    #[test]
    fn windows_uses_linux_home_paths_independent_of_host_os() {
        let manifest = Installation::new_windows(
            "student".into(),
            User {
                full_name: "Student".into(),
                email: "student@example.com".into(),
                home_directory: "/home/student".into(),
            },
        );
        let yaml = serde_yaml_ng::to_string(&manifest).unwrap();
        let parsed = Installation::parse(&yaml).unwrap();
        assert!(parsed.render_settings().unwrap().contains("/home/student"));
        assert_eq!(parsed.spec.platform, "windows");
    }

    #[test]
    fn linux_username_policy_rejects_reserved_or_unsafe_names() {
        for name in [
            "root",
            "nixos",
            "nobody",
            "messagebus",
            "nixbld1",
            "systemd-resolve",
            "DOMAIN\\user",
            "Student",
            "bad;command",
            "../user",
            "1user",
            "",
        ] {
            assert!(validate_linux_username(name).is_err(), "{name}");
        }
        for name in ["student", "student-1", "student_1"] {
            assert!(validate_linux_username(name).is_ok());
        }
    }

    #[test]
    fn rejects_multiple_users_and_relative_homes() {
        let mut manifest = sample();
        manifest
            .spec
            .users
            .get_mut("student")
            .unwrap()
            .home_directory = "relative".into();
        assert!(manifest.validate().is_err());
        manifest.spec.users.clear();
        assert!(manifest.validate().is_err());
    }
}
