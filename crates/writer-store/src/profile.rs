//! Installation-level storage. Developer builds have no implicit route to a
//! daily vault, its saved bindings, or the rclone token, even in release mode.
use std::{
    env, fs, io,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Profile {
    Dev,
    Daily,
}

impl Profile {
    pub fn from_env() -> Result<Self, &'static str> {
        match env::var_os("SANXIU_PROFILE") {
            Some(s) if s == "dev" => Ok(Self::Dev),
            Some(s) if s == "daily" => Ok(Self::Daily),
            None if cfg!(feature = "daily") => Ok(Self::Daily),
            None => Ok(Self::Dev),
            Some(_) => Err("Invalid SANXIU_PROFILE. Choose dev or daily."),
        }
    }

    pub fn current() -> Self {
        // The UI and CLI reject unknown values before opening anything.
        Self::from_env().unwrap_or(Self::Dev)
    }

    pub fn is_dev(self) -> bool {
        self == Self::Dev
    }

    pub fn label(self) -> &'static str {
        if self.is_dev() { "dev" } else { "daily" }
    }

    pub fn namespace(self) -> &'static str {
        if self.is_dev() {
            "sanxiu-dev"
        } else {
            "ulysses-rust"
        }
    }

    pub fn cache_name(self) -> &'static str {
        if self.is_dev() {
            ".sync-cache-dev"
        } else {
            ".sync-cache"
        }
    }

    pub fn config_dir(self) -> Option<PathBuf> {
        self.directory("XDG_CONFIG_HOME", ".config")
    }

    pub fn data_dir(self) -> Option<PathBuf> {
        self.directory("XDG_DATA_HOME", ".local/share")
    }

    fn directory(self, variable: &str, suffix: &str) -> Option<PathBuf> {
        let absolute = |var| {
            env::var_os(var)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
        };
        absolute(variable)
            .or_else(|| absolute("HOME").map(|p| p.join(suffix)))
            .map(|root| root.join(self.namespace()))
    }
}

/// Apply the mode at creation, including missing parents. Never chmod a path
/// chosen by the user or an existing directory belonging to another program.
pub fn create_private_dir(path: &Path) -> io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
}

pub fn needs_confirmation(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_dir() && m.permissions().mode() & 0o077 != 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn permission_check_follows_aliases_but_never_tightens_a_shared_folder() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("parent/vault");
        create_private_dir(&dir).unwrap();
        assert!(!needs_confirmation(&dir));
        assert!(!needs_confirmation(dir.parent().unwrap()));
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o750)).unwrap();
        let alias = root.path().join("alias");
        std::os::unix::fs::symlink(&dir, &alias).unwrap();
        create_private_dir(&alias).unwrap();
        assert!(needs_confirmation(&alias));
        assert_eq!(dir.metadata().unwrap().permissions().mode() & 0o777, 0o750);
    }
}
