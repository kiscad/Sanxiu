//! Explicit, immutable preference handoffs. No fallback to a plain transport,
//! no background jobs, no writer database tables, no shared "latest" pointer.
use super::*;
use writer_core::SheetSnapshot;
use writer_store::{
    drive::repository::object_name,
    preferences::{ThemeMode, WriterPreferences},
};
use writer_ui::code_highlight::resolve_installed_font_family;

const BAD: &str = "Invalid preference record · 偏好记录无效";
const BIND: &str = "Sync notes with this repository first · 请先与该仓库完成笔记同步";
const ENCRYPTED: &str =
    "Preference handoff unavailable on encrypted repositories · 加密仓库暂不支持偏好交接";
const LIMIT: u64 = 4096;

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::sync) struct Fields {
    pub theme: bool,
    pub typeface: bool,
    pub resume: bool,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Theme {
    mode: ThemeMode,
    contrast: bool,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Typography {
    latin: String,
    cjk: String,
    code: String,
    ligatures: bool,
    size: f32,
    leading: f32,
    width: f32,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::sync) struct Position {
    note: String,
    content: [u8; 32],
    pub byte: usize,
}

impl Position {
    pub fn fingerprint(id: &str, created: i64) -> String {
        hash(format!("sanxiu-resume-v1/{created}/{id}"))
    }
    pub fn capture(sheet: &SheetSnapshot, created: i64, byte: usize) -> Self {
        Self {
            note: Self::fingerprint(&sheet.id.0, created),
            content: sheet.content_id(),
            byte,
        }
    }
    pub fn identifies(&self, id: &str, created: i64) -> bool {
        self.note == Self::fingerprint(id, created)
    }
    pub fn matches(&self, sheet: &SheetSnapshot) -> bool {
        sheet.content_id() == self.content && sheet.text_string().is_char_boundary(self.byte)
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::sync) struct Record {
    version: u8,
    pub when: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    theme: Option<Theme>,
    #[serde(skip_serializing_if = "Option::is_none")]
    typography: Option<Typography>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume: Option<Position>,
}

fn font(name: &str, default: &str) -> String {
    if name == default {
        return default.into();
    }
    resolve_installed_font_family(name)
        .filter(|s| valid_family(s))
        .unwrap_or_else(|| default.into())
}
fn valid_family(name: &str) -> bool {
    !name.trim().is_empty()
        && name.len() <= 160
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || " -._()+".contains(c))
        && !name.contains("..")
}
impl Record {
    pub fn capture(
        p: &WriterPreferences,
        fields: Fields,
        resume: Option<Position>,
        when: i64,
    ) -> Result<Self> {
        let r = Self {
            version: 1,
            when,
            theme: fields.theme.then_some(Theme {
                mode: p.theme,
                contrast: p.high_contrast,
            }),
            typography: fields.typeface.then(|| Typography {
                latin: font(&p.font_latin, "System Default"),
                cjk: font(&p.font_cjk, "System Default"),
                code: font(&p.font_code, "Auto"),
                ligatures: p.code_ligatures,
                size: p.font_size_px,
                leading: p.line_height,
                width: p.editor_width_px,
            }),
            resume: if fields.resume {
                Some(resume.ok_or("Open a note first · 请先打开笔记")?)
            } else {
                None
            },
        };
        r.check()?;
        Ok(r)
    }
    pub fn fields(&self) -> Fields {
        Fields {
            theme: self.theme.is_some(),
            typeface: self.typography.is_some(),
            resume: self.resume.is_some(),
        }
    }
    fn check(&self) -> Result<()> {
        if self.version != 1
            || self.fields() == Fields::default()
            || !(1..=u32::MAX as i64).contains(&self.when)
            || self.typography.as_ref().is_some_and(|t| {
                !valid_family(&t.latin)
                    || !valid_family(&t.cjk)
                    || !valid_family(&t.code)
                    || !(12.0..=28.0).contains(&t.size)
                    || !(1.2..=2.2).contains(&t.leading)
                    || !(480.0..=1080.0).contains(&t.width)
            })
            || self.resume.as_ref().is_some_and(|r| {
                r.note.len() != 64 || !r.note.bytes().all(|b| b.is_ascii_hexdigit())
            })
        {
            return Err(BAD.into());
        }
        Ok(())
    }
    pub fn update(&self, p: &mut WriterPreferences, fields: Fields) -> bool {
        if fields.theme
            && let Some(t) = &self.theme
        {
            p.theme = t.mode;
            p.high_contrast = t.contrast;
        }
        if fields.typeface
            && let Some(t) = &self.typography
        {
            p.font_size_px = t.size;
            p.line_height = t.leading;
            p.editor_width_px = t.width;
            p.code_ligatures = t.ligatures;
            p.font_latin = font(&t.latin, "System Default");
            p.font_cjk = font(&t.cjk, "System Default");
            p.font_code = font(&t.code, "Auto");
            return p.font_latin != t.latin || p.font_cjk != t.cjk || p.font_code != t.code;
        }
        false
    }
}

pub(in crate::sync) struct Entry {
    pub code: String,
    pub record: Record,
}
pub(in crate::sync) enum Request {
    Send(Record),
    List,
}
pub(in crate::sync) enum Response {
    Sent(String),
    Recent(Vec<Entry>),
}

pub(in crate::sync) fn run(
    root: &Path,
    cfg: &Settings,
    request: Request,
    cancel: Arc<AtomicBool>,
) -> Result<Response> {
    if Settings::load(&Settings::path(root)?)? != *cfg || cfg.base().is_none() {
        return Err(BIND.into());
    }
    if cfg.ssh && cfg.endpoint.trim().starts_with("age+") {
        return Err(ENCRYPTED.into());
    }
    let remote = connect(cfg, cancel.clone())?;
    exchange(cfg, &*remote, request, &cancel)
}

// 16 lowercase hex digits retain the standard immutable object contract.
// The last six describe a five-minute bucket so the receiver can bound the
// number of small reads. Times order a picker, never resolve a conflict.
fn namespace_prefix(space: &str) -> String {
    hash(format!("sanxiu/appearance/v1/{space}"))[..10].to_owned()
}
fn namespace(prefix: &str, when: i64) -> String {
    format!("{prefix}{:06x}", when / 300)
}

pub(super) fn exchange(
    cfg: &Settings,
    remote: &dyn Remote,
    request: Request,
    cancel: &AtomicBool,
) -> Result<Response> {
    let base = cfg.base().ok_or(BIND)?;
    if cancel.load(Ordering::Acquire) {
        return Err(CANCELLED.into());
    }
    let space = cfg.namespace();
    let names = remote.list()?;
    if (cfg.ssh && cfg.endpoint.trim().starts_with("age+"))
        || names
            .iter()
            .any(|n| n.starts_with("04-") || n.starts_with("05-"))
    {
        return Err(ENCRYPTED.into());
    }
    let history = History::from_names(names.clone(), &space)?;
    if !history.descends_from(&base.revision)
        || history
            .revisions
            .get(&base.revision)
            .is_none_or(|t| t.digest != base.digest)
    {
        return Err(BIND.into());
    }
    let prefix = namespace_prefix(&space);
    let tmp = tempfile::tempdir().map_err(err)?;
    let read = |name: &str| -> Result<Entry> {
        if cancel.load(Ordering::Acquire) {
            return Err(CANCELLED.into());
        }
        let path = tmp.path().join(name);
        remote.download(name, &path, LIMIT)?;
        let bytes = fs::read(path).map_err(err)?;
        if bytes.is_empty() || bytes.len() as u64 > LIMIT {
            return Err(BAD.into());
        }
        let record: Record = serde_json::from_slice(&bytes).map_err(|_| BAD)?;
        record.check()?;
        let digest = hash(&bytes);
        if object_name(&namespace(&prefix, record.when), &digest) != name {
            return Err(BAD.into());
        }
        Ok(Entry {
            code: digest[..12].into(),
            record,
        })
    };
    match request {
        Request::Send(record) => {
            record.check()?;
            let data = serde_json::to_vec(&record).map_err(err)?;
            if data.len() as u64 > LIMIT {
                return Err(BAD.into());
            }
            let name = object_name(&namespace(&prefix, record.when), &hash(&data));
            if !names.contains(&name) {
                if cancel.load(Ordering::Acquire) {
                    return Err(CANCELLED.into());
                }
                let src = tmp.path().join("upload");
                fs::write(&src, data).map_err(err)?;
                remote.upload(&src, &name)?;
            }
            Ok(Response::Sent(read(&name)?.code))
        }
        Request::List => {
            let key = format!("02-{prefix}");
            let mut candidates = names
                .into_iter()
                .filter(|n| {
                    n.starts_with(&key) && crate::drive::transport::object_digest(n, 1).is_ok()
                })
                .collect::<Vec<_>>();
            candidates.sort_unstable();
            candidates.dedup();
            let mut rows = candidates
                .iter()
                .rev()
                .take(12)
                .map(|n| read(n))
                .collect::<Result<Vec<_>>>()?;
            rows.sort_by_key(|r| std::cmp::Reverse(r.record.when));
            Ok(Response::Recent(rows))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn strict_whitelist_font_fallback_and_utf8_anchor() {
        let sheet = SheetSnapshot::new(
            writer_core::SheetId("sensitive-note-id".into()),
            writer_core::GroupId("group".into()),
            "夜风",
        );
        let fields = Fields {
            theme: true,
            typeface: true,
            resume: true,
        };
        let p = WriterPreferences {
            theme: ThemeMode::Dark,
            last_export_style: Some("/home/host/private-token".into()),
            chinese: Some(true),
            daily_word_goal: 43123,
            ..Default::default()
        };
        let mut record =
            Record::capture(&p, fields, Some(Position::capture(&sheet, 17, 3)), 100).unwrap();
        record.typography.as_mut().unwrap().latin = "Sanxiu Absent Family For Tests".into();
        let data = serde_json::to_string(&record).unwrap();
        for forbidden in [
            "sensitive-note-id",
            "夜风",
            "private-token",
            "/home/",
            "chinese",
            "daily_word_goal",
            "endpoint",
            "window",
            "device",
            "binding",
            "credential",
            "channel",
        ] {
            assert!(!data.contains(forbidden));
        }
        let mut forged = serde_json::to_value(&record).unwrap();
        forged["endpoint"] = "/test".into();
        assert!(serde_json::from_value::<Record>(forged).is_err());
        let mut local = WriterPreferences::default();
        assert!(record.update(
            &mut local,
            Fields {
                typeface: true,
                ..Default::default()
            }
        ));
        assert_eq!(local.font_latin, "System Default");
        assert_eq!(local.theme, ThemeMode::Light);
        record.update(
            &mut local,
            Fields {
                theme: true,
                ..Default::default()
            },
        );
        assert_eq!(local.theme, ThemeMode::Dark);
        let pos = record.resume.as_mut().unwrap();
        assert!(pos.identifies("sensitive-note-id", 17) && pos.matches(&sheet));
        assert!(!pos.identifies("sensitive-note-id", 18));
        pos.byte = 1;
        assert!(!pos.matches(&sheet));
        record.typography.as_mut().unwrap().latin = "/home/private".into();
        assert!(record.check().is_err());
        assert!(Record::capture(&p, Fields::default(), None, 100).is_err());
    }
}
