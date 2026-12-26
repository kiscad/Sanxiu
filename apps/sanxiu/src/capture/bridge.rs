//! Private spool shared with the Native Messaging host. Only the process
//! holding WriterStore's vault lease may consume requests.
use super::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};
use sanxiu_store::{
    profile::{Profile, create_private_dir},
    vault_lock::vault_local_id,
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const MAX: u64 = 92 * 1024 * 1024;
#[derive(Serialize, Deserialize)]
struct Binding {
    target: String,
    label: String,
    vault: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    v: u16,
    target: String,
    request_id: String,
    action: String,
    #[serde(default)]
    event_id: String,
    #[serde(default)]
    note: String,
    #[serde(default)]
    separate: bool,
    input: Option<CaptureInput>,
}
#[derive(Default, Serialize, Deserialize)]
struct Ack {
    target: String,
    request_id: String,
    status: String,
    scope: String,
    missing: usize,
    digest: String,
}
#[derive(Default, Serialize)]
pub(super) struct Report {
    pub committed: usize,
    pub failed: usize,
    pub deferred: usize,
    #[serde(skip)]
    pub open: Option<(String, String)>,
}

fn key(root: &Path) -> Result<String> {
    let m = root.metadata()?;
    let mut hash = Sha256::new();
    hash.update(Profile::current().label());
    hash.update(m.dev().to_le_bytes());
    hash.update(m.ino().to_le_bytes());
    hash.update(root.canonicalize()?.as_os_str().as_encoded_bytes());
    hash.update(vault_local_id(root)?);
    Ok(format!("{:x}", hash.finalize()))
}
fn base() -> Result<PathBuf> {
    Ok(Profile::current()
        .config_dir()
        .ok_or("configuration unavailable")?
        .join("capture-v1"))
}
fn check(path: &Path, folder: bool) -> io::Result<()> {
    let m = path.symlink_metadata()?;
    if m.mode() & 0o077 != 0
        || m.uid() != unsafe { libc::geteuid() }
        || if folder {
            !m.is_dir()
        } else {
            !m.is_file() || m.nlink() != 1
        }
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "unsafe browser spool permissions",
        ));
    }
    Ok(())
}
fn read(path: &Path, max: u64) -> io::Result<Vec<u8>> {
    check(path, false)?;
    let mut buf = vec![];
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if file.metadata()?.len() > max {
        return Err(io::ErrorKind::InvalidData.into());
    }
    file.take(max + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > max {
        return Err(io::Error::from(io::ErrorKind::InvalidData));
    }
    Ok(buf)
}
fn publish<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let parent = path.parent().ok_or("invalid spool")?;
    check(parent, true)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(&serde_json::to_vec(value)?)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}
fn valid(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn binding(base: &Path) -> Result<Binding> {
    check(base, true)?;
    let b: Binding = serde_json::from_slice(&read(&base.join("binding.json"), 4096)?)?;
    if !valid(&b.target) {
        return Err("invalid browser binding".into());
    }
    Ok(b)
}
pub(super) fn bound(root: &Path) -> bool {
    base()
        .and_then(|dir| Ok(binding(&dir)?.vault == key(root)?))
        .unwrap_or(false)
}
// The native host uses the same advisory lock for final publication and
// cancellation. Never let a rejected or stale delivery block a later one.
fn lock(dir: &Path) -> Result<fs::File> {
    check(dir, true)?;
    let handle = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
        .open(dir)?;
    handle.try_lock()?;
    Ok(handle)
}
pub(super) fn bind(root: &Path) -> Result<()> {
    let dir = base()?;
    for path in [
        dir.clone(),
        dir.join("pending"),
        dir.join("receipts"),
        dir.join("targets"),
    ] {
        create_private_dir(&path)?;
        check(&path, true)?;
    }
    let _guard = lock(&dir)?;
    let vault = key(root)?;
    let saved = dir.join("targets").join(&vault);
    // Switching vaults suspends the existing target. Only explicitly
    // unbinding revokes it. No name, title or path is sent to Chromium.
    let b = if saved.try_exists()? {
        let b: Binding = serde_json::from_slice(&read(&saved, 4096)?)?;
        if b.vault != vault || !valid(&b.target) {
            return Err("Invalid target record".into());
        }
        b
    } else {
        let target = uuid::Uuid::new_v4().simple().to_string();
        let label = format!("Sanxiu · {} · {}", Profile::current().label(), &target[..6]);
        let b = Binding {
            target,
            label,
            vault,
        };
        publish(&saved, &b)?;
        b
    };
    publish(&dir.join("binding.json"), &b)
}
pub(super) fn unbind(root: &Path) -> Result<()> {
    let dir = base()?;
    let guard = lock(&dir)?;
    if !bound(root) {
        return Err("No matching browser · 尚未绑定此文库".into());
    }
    let targets = dir.join("targets");
    check(&targets, true)?;
    let saved = targets.join(key(root)?);
    if saved.try_exists()? {
        fs::remove_file(saved)?;
        fs::File::open(targets)?.sync_all()?;
    }
    fs::remove_file(dir.join("binding.json"))?;
    guard.sync_all()?;
    Ok(())
}
pub(super) fn pending() -> bool {
    base().is_ok_and(|p| {
        p.join("binding.json").is_file()
            && fs::read_dir(p.join("pending")).is_ok_and(|mut items| {
                items.any(|e| e.is_ok_and(|e| e.path().extension().is_some_and(|x| x == "json")))
            })
    })
}
pub(super) fn drain(root: &Path) -> Result<Report> {
    let dir = base()?;
    let _guard = lock(&dir)?;
    let binding = binding(&dir)?;
    if binding.vault != key(root)? {
        return Err("Browser is bound to another vault · 浏览器目标文库已变化".into());
    }
    consume(root, &dir, &binding)
}
fn consume(root: &Path, dir: &Path, b: &Binding) -> Result<Report> {
    let pending = dir.join("pending");
    let done = dir.join("receipts");
    check(&pending, true)?;
    check(&done, true)?;
    let mut report = Report::default();
    let mut paths = vec![];
    for entry in fs::read_dir(&pending)?.take(4096).flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|x| x == "json")
            && path.file_stem().and_then(|p| p.to_str()).is_some_and(valid)
            && let Ok(time) = fs::symlink_metadata(&path).and_then(|m| m.modified())
        {
            paths.push((time, path))
        }
    }
    paths.sort();
    let db = CaptureStore::open(root)?;
    // A native client can enqueue a follow-up while the app is closed.
    // Defer actions until after all visible saves, regardless of filename.
    let mut actions = vec![];
    for (_, p) in paths {
        let Ok(body) = read(&p, MAX) else {
            report.deferred += 1;
            continue;
        };
        let digest = format!("{:x}", Sha256::digest(&body));
        let req = serde_json::from_slice::<Request>(&body).ok();
        let id = p.file_stem().unwrap().to_str().unwrap();
        let file = done.join(p.file_name().unwrap());
        if file.try_exists()? {
            let Some(old) = read(&file, 4096)
                .ok()
                .and_then(|b| serde_json::from_slice::<Ack>(&b).ok())
            else {
                report.deferred += 1;
                continue;
            };
            if old.digest == digest && old.request_id == id && old.target == b.target {
                fs::remove_file(&p)?;
            } else {
                report.deferred += 1
            }
            continue;
        }
        if req.as_ref().is_some_and(|r| r.target != b.target) {
            report.deferred += 1;
            continue;
        }
        let ack = Ack {
            target: b.target.clone(),
            request_id: id.to_owned(),
            status: "failed".into(),
            digest,
            ..Default::default()
        };
        let req = req.filter(|r| r.v == 1 && r.request_id == id);
        if req
            .as_ref()
            .is_some_and(|r| r.action != "save" && r.input.is_none())
        {
            actions.push((p, file, ack, req));
        } else {
            process(&db, root, dir, b, &mut report, (p, file, ack, req))?;
        }
    }
    // Process open last so a queued cancellation cannot leave behind
    // a stale navigation command for an undone request.
    actions.sort_by_key(|(_, _, _, request)| request.as_ref().is_some_and(|r| r.action == "open"));
    for job in actions {
        process(&db, root, dir, b, &mut report, job)?
    }
    Ok(report)
}
fn process(
    db: &CaptureStore,
    root: &Path,
    dir: &Path,
    b: &Binding,
    report: &mut Report,
    (p, file, mut ack, req): (PathBuf, PathBuf, Ack, Option<Request>),
) -> Result<()> {
    if binding(dir)?.target != b.target || key(root)? != b.vault {
        return Err("Browser binding changed".into());
    }
    let result = (|| -> Result<()> {
        let r = req.ok_or("invalid request")?;
        if r.action == "save" {
            let input = r
                .input
                .filter(|v| v.request_id == r.request_id)
                .ok_or("incorrect payload")?;
            let result = if r.separate {
                db.save_separate(input)?
            } else {
                db.save(input)?
            };
            ack.scope = result.scope;
            ack.missing = result.missing_images;
            if result.undone {
                ack.status = "cancelled".into();
                return Ok(());
            }
        } else {
            if r.separate || r.input.is_some() || !valid(&r.event_id) {
                return Err("invalid event".into());
            }
            let rc = db.receipt(&r.event_id)?.ok_or("missing event")?;
            match r.action.as_str() {
                "undo" => {
                    if !rc.undone {
                        db.undo(&r.event_id)?
                    }
                    let old = dir.join("receipts").join(format!("{}.json", r.event_id));
                    if old.try_exists()? {
                        let mut receipt: Ack = serde_json::from_slice(&read(&old, 4096)?)?;
                        if receipt.target == b.target && receipt.request_id == r.event_id {
                            receipt.status = "cancelled".into();
                            publish(&old, &receipt)?;
                        }
                    }
                }
                "note" if !rc.undone => db.add_note(&r.event_id, &r.note)?,
                "open" if !rc.undone => {
                    if db
                        .get(&rc.source_id, Some(&rc.revision_id))?
                        .summary
                        .trashed
                    {
                        return Err("source removed".into());
                    }
                    report.open = Some((rc.source_id.clone(), rc.revision_id.clone()));
                }
                _ => return Err("invalid action".into()),
            }
            ack.scope = rc.scope;
            ack.missing = rc.missing_images;
        }
        ack.status = "committed".into();
        Ok(())
    })();
    // A temporary write failure must keep the only remaining copy. A
    // malformed input is terminal and can be acknowledged as rejected.
    if let Err(ref err) = result
        && !matches!(
            err.downcast_ref::<StoreError>(),
            None | Some(StoreError::IntegrityFailed(_) | StoreError::NotFound(_))
        )
    {
        report.deferred += 1;
        return Ok(());
    }
    if result.is_err() {
        report.failed += 1
    } else {
        report.committed += 1
    }
    publish(&file, &ack)?;
    fs::remove_file(p)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use sanxiu_store::writer_queue::WriterStore;

    #[test]
    fn separate_envelope_and_open_follow_the_exact_live_receipt() -> Result<()> {
        let root = tempfile::tempdir()?;
        let _notes = WriterStore::open(root.path())?;
        let db = CaptureStore::open(root.path())?;
        let dir = root.path().join("spool");
        let pending = dir.join("pending");
        let done = dir.join("receipts");
        for path in [&dir, &pending, &done] {
            create_private_dir(path)?;
        }
        let b = Binding {
            target: "a".repeat(32),
            label: "test".into(),
            vault: key(root.path())?,
        };
        publish(&dir.join("binding.json"), &b)?;
        let drain = || consume(root.path(), &dir, &b);
        let id = |i: u32| format!("{i:032x}");
        let name = |i| format!("{}.json", id(i));
        let save = |i, separate| {
            publish(
                &pending.join(name(i)),
                &json!({
                    "v":1, "action":"save", "target":b.target,"request_id":id(i), "separate":separate,
                    "input":{"request_id":id(i),"url":"https://learning.example.org/multiple",
                             "platform":"web","scope":"partial","title":format!("文章 {i}"),
                             "blocks":[{"kind":"paragraph","text":format!("合成材料 {i}")}]}
                }),
            )
        };
        let action = |i, event, action| {
            publish(
                &pending.join(name(i)),
                &json!({"v":1,"target":b.target,"action":action,"request_id":id(i),"event_id":id(event)}),
            )
        };
        save(1, true)?;
        save(2, true)?;
        save(3, false)?;
        assert_eq!(drain()?.committed, 3);
        let a = db.receipt(&id(1))?.unwrap();
        let second = db.receipt(&id(2))?.unwrap();
        let ordinary = db.receipt(&id(3))?.unwrap();
        assert_ne!(a.source_id, second.source_id);
        assert_ne!(a.source_id, ordinary.source_id);
        db.supplement(
            &a.source_id,
            CaptureInput {
                text: "补完后的版本".into(),
                scope: "full".into(),
                ..Default::default()
            },
        )?;
        assert_ne!(
            db.get(&a.source_id, None)?.summary.revision_id,
            a.revision_id
        );
        action(4, 1, "open")?;
        assert_eq!(
            drain()?.open,
            Some((a.source_id.clone(), a.revision_id.clone()))
        );
        action(5, 1, "open")?;
        action(6, 1, "undo")?;
        let report = drain()?;
        assert_eq!(report.failed, 1);
        assert_eq!(report.open, None);
        db.set_trashed(&second.source_id, true)?;
        action(7, 2, "open")?;
        let report = drain()?;
        assert_eq!((report.failed, report.open), (1, None));
        fs::remove_file(done.join(name(1)))?;
        save(1, true)?;
        assert_eq!(drain()?.committed, 1);
        assert!(db.receipt(&id(1))?.unwrap().undone);
        fs::remove_file(done.join(name(2)))?;
        save(2, false)?;
        assert_eq!(drain()?.failed, 1);
        assert_eq!(db.receipt(&id(2))?.unwrap(), second);
        publish(
            &pending.join(name(8)),
            &json!({
                "v":1,"action":"undo","separate":true,"target":b.target,
                "request_id":id(8),"event_id":id(3)
            }),
        )?;
        assert_eq!(drain()?.failed, 1);
        assert!(!db.receipt(&id(3))?.unwrap().undone);
        Ok(())
    }
}
