//! Local-only recovery browser. A directory can contain more than one
//! namespace. No sync binding, active vault or network connection is needed.
use super::*;

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Version {
    file: PathBuf,
    pub id: String,
    pub channel: String,
    /// Advisory label only. A missing or ambiguous marker has no attribution.
    pub device: Option<String>,
    pub head: bool,
    pub when: i64,
    pub sheets: u64,
    pub digest: String,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Catalog {
    pub source: PathBuf,
    pub versions: Vec<Version>,
}

impl Catalog {
    pub fn open(path: &Path) -> Result<Self> {
        let mut versions = Vec::new();
        if path.symlink_metadata().map_err(err)?.is_dir() {
            let mut groups = BTreeMap::<String, Vec<String>>::new();
            for name in Directory(path).list()? {
                if let Some(namespace) = bundle_namespace(&name)
                    .map(|(_, ns)| ns)
                    .or_else(|| origin::parse(&name).map(|(ns, _, _)| ns))
                {
                    groups.entry(namespace.into()).or_default().push(name);
                }
            }
            for (channel, names) in groups {
                let history = History::from_names(names, &channel)?;
                for tip in history.revisions.values() {
                    versions.push(Version {
                        file: path.join(&tip.name),
                        id: tip.id(),
                        channel: channel.clone(),
                        device: tip.source.clone(),
                        head: history.heads.contains(tip),
                        when: tip.when,
                        sheets: tip.sheets,
                        digest: tip.digest.clone(),
                    });
                }
            }
            versions.sort_by(|a, b| {
                b.head
                    .cmp(&a.head)
                    .then_with(|| b.when.cmp(&a.when))
                    .then_with(|| a.id.cmp(&b.id))
            });
        } else {
            let temp = tempfile::tempdir().map_err(err)?;
            let manifest = materialize(path, &temp.path().join("snapshot"))?;
            versions.push(Version {
                file: path.to_owned(),
                id: manifest.sha256,
                channel: String::new(),
                device: None,
                head: false,
                when: manifest.created_at_secs,
                sheets: manifest.sheets,
                digest: manifest.digest,
            });
        }
        if versions.is_empty() {
            return Err("No repository snapshots · 此目录没有可识别的仓库版本，请选择包含 .bundle 文件的目录".into());
        }
        Ok(Self {
            source: path.to_owned(),
            versions,
        })
    }

    pub fn verify(&self) -> Result<()> {
        if self.source.is_dir() {
            archive::verify_all(&self.source)?;
        }
        if Self::open(&self.source)? != *self {
            return Err(CHANGED.into());
        }
        Ok(())
    }
}

impl Version {
    pub fn recover(&self, target: &Path, restore: bool) -> Result<()> {
        let parent = target
            .parent()
            .ok_or("Choose a new destination · 请选择新位置")?;
        let parent = parent.canonicalize().map_err(err)?;
        if !self.channel.is_empty()
            && self
                .file
                .parent()
                .is_some_and(|p| p.canonicalize().is_ok_and(|repo| parent.starts_with(repo)))
        {
            return Err(
                "Choose a destination outside the repository · 请选择仓库以外的位置".into(),
            );
        }
        if !restore
            && (target.extension().is_none_or(|e| e != "bundle")
                || target
                    .file_name()
                    .is_some_and(|n| n.as_encoded_bytes().starts_with(b"01-")))
        {
            return Err("Use a .bundle name outside the reserved 01- prefix · 请使用 .bundle 后缀，避开仓库保留的 01- 前缀".into());
        }
        if restore {
            if target.symlink_metadata().is_ok_and(|m| {
                !m.is_dir() || fs::read_dir(target).map_or(true, |mut d| d.next().is_some())
            }) || parent
                .ancestors()
                .any(|p| p.join("library.sqlite").symlink_metadata().is_ok())
            {
                return Err("Choose a new or empty folder outside an existing vault · 请选择文库以外的新目录或空目录，已有内容不会被覆盖".into());
            }
        } else if target.symlink_metadata().is_ok() {
            return Err("File already exists · 目标文件已存在，请换一个名称".into());
        }
        let temp = if restore {
            tempfile::tempdir()
        } else {
            tempfile::tempdir_in(&parent)
        }
        .map_err(err)?;
        let full = temp.path().join("snapshot");
        let manifest = materialize(&self.file, &full)?;
        if self.digest != manifest.digest || (self.channel.is_empty() && self.id != manifest.sha256)
        {
            return Err(CHANGED.into());
        }
        if restore {
            let store = VaultBundle::restore(&full, target, MAX_BUNDLE_BYTES).map_err(err)?;
            store.verify_integrity().map_err(err)?;
            if VaultBundle::logical_digest(&store).map_err(err)? != self.digest {
                return Err(DAMAGED.into());
            }
        } else {
            fs::hard_link(&full, target).map_err(err)?;
            File::open(parent).and_then(|p| p.sync_all()).map_err(err)?;
        }
        Ok(())
    }
}
