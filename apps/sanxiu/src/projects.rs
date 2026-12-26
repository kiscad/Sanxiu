//! Project hierarchy and read-only imports from a mounted Markdown folder.
//! External copies never write back. Retain the scanned body until an explicit
//! choice has been made, including when the file changes during confirmation.
use super::*;
use gpui_kit::{ElementId, Role};
use std::path::Path;
type Root = gpui_kit::Stateful<gpui_kit::Div>;
#[derive(Default)]
pub(super) struct ProjectUi {
    copying: Option<FolderId>,
    error: String,
    scroll: gpui_kit::ScrollHandle,
    request: u64,
    busy: bool,
    selected: Option<usize>,
    stamps: HashMap<PathBuf, Stamp>,
    pending: Option<VersionChoice>,
    originals: HashMap<PathBuf, String>,
    version: usize,
}
#[derive(PartialEq, Eq, Clone)]
struct Stamp {
    len: u64,
    modified: SystemTime,
    #[cfg(unix)]
    identity: (u64, u64),
}
impl Stamp {
    fn read(path: &Path) -> std::io::Result<Self> {
        let metadata = std::fs::symlink_metadata(path)?;
        if !metadata.is_file() {
            return Err(std::io::Error::other("Not a regular file"));
        }
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Ok(Self {
            len: metadata.len(),
            modified: metadata.modified()?,
            #[cfg(unix)]
            identity: (metadata.dev(), metadata.ino()),
        })
    }
}
struct VersionChoice {
    path: PathBuf,
    old: String,
    latest: String,
    stamp: Stamp,
    target: FolderId,
    diff_start: usize,
}
struct Scan {
    path: PathBuf,
    mount: ExternalFolderMount,
    files: Vec<PathBuf>,
    stamps: HashMap<PathBuf, Stamp>,
}
impl Scan {
    fn open(path: PathBuf) -> Result<Self, String> {
        if !path.is_absolute() {
            return Err("Enter an absolute folder path".into());
        }
        let path = path.canonicalize().map_err(|e| e.to_string())?;
        let mut mount = ExternalFolderMount::open(&path, "md").map_err(|e| e.to_string())?;
        let files = mount.scan().map_err(|e| e.to_string())?;
        let mut stamps = HashMap::new();
        for rel in &files {
            let stamp =
                Stamp::read(&path.join(rel)).map_err(|e| format!("{} · {e}", rel.display()))?;
            stamps.insert(rel.clone(), stamp);
        }
        Ok(Self {
            path,
            mount,
            files,
            stamps,
        })
    }
}

fn project_rows<'a>(
    pid: &FolderId,
    children: &HashMap<&FolderId, Vec<&'a FolderNode>>,
    collapsed: &HashSet<FolderId>,
) -> Vec<(&'a FolderNode, usize, bool)> {
    let mut rows = vec![];
    let mut visited = HashSet::new();
    // Iterative depth-first traversal avoids a depth limit for imported trees.
    let mut stack: Vec<_> = children
        .get(pid)
        .into_iter()
        .flatten()
        .rev()
        .map(|g| (*g, 1usize))
        .collect();

    while let Some((g, level)) = stack.pop() {
        if !visited.insert(&g.id) {
            continue;
        }
        let nested = children.get(&g.id);
        rows.push((g, level, nested.is_some()));
        if let Some(kids) = nested
            && !collapsed.contains(&g.id)
        {
            stack.extend(kids.iter().rev().map(|child| (*child, level + 1)));
        }
    }
    rows
}

impl WriterWorkspace {
    pub(super) fn open_new_project_dialog(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.project_ui.error.clear();
        let name = format!(
            "{} {}",
            self.ui.text("Study project", "学习项目"),
            self.projects.len() + 1
        );
        let hint = self.ui.text(
            "Project name, e.g. Circuit design",
            "项目名称，例如「电路设计」",
        );
        self.project_name_input.update(cx, |i, cx| {
            i.set_placeholder(hint, w, cx);
            i.set_value(name, w, cx);
        });
        self.enter_overlay(OverlayMode::NewProjectDialog, w, cx);
        w.focus(&self.project_name_input.read(cx).focus_handle(cx), cx);
        cx.notify();
    }

    pub(super) fn confirm_project_from_dialog(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.has_child(cx) || self.save_error.is_some() {
            self.project_ui.error = self
                .ui
                .text("Finish pending edits first", "请先处理未保存的编辑")
                .into();
            cx.notify();
            return;
        }
        self.after_save(w, cx, |s, w, cx| {
            if s.overlay != OverlayMode::NewProjectDialog {
                return;
            }
            s.confirm_create_project(cx);
            if s.overlay == OverlayMode::None {
                s.focus_editor(w, cx);
            }
        });
    }
    pub(super) fn confirm_create_project(&mut self, cx: &mut Context<Self>) {
        if self.has_child(cx) || !self.saved(cx) {
            self.project_ui.error = self
                .ui
                .text("Finish edits first", "请先完成当前编辑")
                .into();
            cx.notify();
            return;
        }
        let name = self.project_name_input.read(cx).value().trim().to_owned();
        if name.is_empty() {
            self.project_ui.error = self
                .ui
                .text("Enter a project name", "请输入项目名称")
                .into();
            cx.notify();
            return;
        }
        let pid = FolderId(format!("proj-{}", uuid::Uuid::new_v4()));
        match self.store.create_study_project(pid, &name, now_secs()) {
            Ok(layout) => {
                self.expanded_projects.insert(layout.project_id);
                self.overlay = OverlayMode::None;
                self.prior_focus = None;
                self.select_library_view(LibraryFilterView::Group(layout.main_group_id), cx);
                self.status_banner = format!(
                    "{} · {name}",
                    self.ui.text("Created study project", "已创建学习项目")
                );
            }
            Err(e) => {
                self.project_ui.error = format!(
                    "{} · {e}",
                    self.ui.text("Could not create project", "项目创建失败")
                );
                self.status_banner = self.project_ui.error.clone();
            }
        }
        cx.notify();
    }

    fn copy_project(&mut self, pid: FolderId, cx: &mut Context<Self>) {
        if self.project_ui.copying.is_some() || self.has_child(cx) {
            self.status_banner = self
                .ui
                .text(
                    "Finish the current edit or project copy first",
                    "请先完成当前编辑或项目复制",
                )
                .into();
            cx.notify();
            return;
        }
        let Some(project) = self.projects.iter().find(|p| p.id == pid) else {
            return;
        };
        let stem = format!("{} {}", project.name, self.ui.text("Copy", "副本"));
        let mut name = stem.clone();
        for i in 2.. {
            if !self.projects.iter().any(|p| p.name == name) {
                break;
            }
            name = format!("{stem} {i}");
        }
        let generation = self.generation;
        self.project_ui.copying = Some(pid.clone());
        let repo = self.repo.clone();
        let original_view = self.library_view.clone();
        let original_target = self.command_target();
        let selected = original_target.clone();
        let task = cx.background_spawn(async move {
            let (id, map) = repo
                .duplicate_project(&pid, &name, now_secs())
                .map_err(|e| e.to_string())?;
            let copied = selected.and_then(|target| map.get(&target).cloned());
            Ok::<_, String>((id, copied, map.len(), name))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                if s.generation != generation {
                    return;
                }
                s.project_ui.copying = None;
                match result {
                    Ok((id, copied, count, name)) => {
                        s.expanded_projects.insert(id.clone());
                        s.refresh_lists();

                        if s.overlay == OverlayMode::None
                            && s.library_view == original_view
                            && s.command_target() == original_target
                            && !s.has_child(cx)
                            && !s.saves.pending()
                            && s.save_error.is_none()
                        {
                            let group = copied
                                .as_ref()
                                .and_then(|id| s.repo.sheet_summary(id).ok())
                                .map(|row| row.group_id)
                                .or_else(|| {
                                    s.project_layouts.get(&id).map(|l| l.main_group_id.clone())
                                });
                            if let Some(group) = group {
                                s.select_library_view(LibraryFilterView::Group(group), cx);
                                if let Some(target) = copied {
                                    s.open_sheet(target, cx);
                                }
                            }
                        }
                        s.status_banner = format!(
                            "{} · {name} · {count} {}",
                            s.ui.text("Project duplicated", "已复制项目"),
                            s.ui.text("notes", "篇")
                        );
                    }
                    Err(e) => {
                        s.status_banner =
                            format!("{} · {e}", s.ui.text("Duplicate failed", "复制失败"))
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn open_external_folder_dialog(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.project_ui.request += 1;
        self.project_ui.busy = false;
        self.project_ui.selected = None;
        self.project_ui.pending = None;
        self.external_sync_status.clear();
        let hint = self.ui.text(
            "Absolute folder path (e.g. /home/user/notes)...",
            "文件夹绝对路径，例如 /home/user/notes",
        );
        self.external_folder_input
            .update(cx, |i, cx| i.set_placeholder(hint, w, cx));
        if let Some(p) = &self.external_mount_path {
            let path = p.display().to_string();
            self.external_folder_input
                .update(cx, |i, cx| i.set_value(path, w, cx));
        }
        self.enter_overlay(OverlayMode::ExternalFolderDialog, w, cx);
        w.focus(&self.external_folder_input.read(cx).focus_handle(cx), cx);
        cx.notify();
    }

    pub(super) fn mount_external_folder(&mut self, cx: &mut Context<Self>) {
        let path = self.entered_path(cx);
        self.finish_scan(Scan::open(path), cx);
    }
    fn entered_path(&self, cx: &Context<Self>) -> PathBuf {
        let input = self.external_folder_input.read(cx).value();
        let raw = input.trim();
        if let Some(tail) = raw.strip_prefix("~/")
            && let Some(home) = std::env::var_os("HOME")
        {
            return PathBuf::from(home).join(tail);
        }
        PathBuf::from(raw)
    }
    fn rescan_external_folder(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = self.external_mount_path.clone() {
            self.scan_path(path, cx);
        }
    }
    fn scan_path(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.project_ui.busy {
            return;
        }
        self.project_ui.pending = None;
        self.project_ui.selected = None;
        self.project_ui.request += 1;
        self.external_sync_status = self.ui.text("Scanning…", "扫描中…").into();
        self.project_ui.busy = true;
        {
            let request = self.project_ui.request;
            let generation = self.generation;
            let task = cx.background_spawn(async move { Scan::open(path) });
            cx.spawn(async move |this, cx| {
                let scan = task.await;
                let _ = this.update(cx, |s, cx| {
                    if s.generation == generation
                        && s.project_ui.request == request
                        && s.overlay == OverlayMode::ExternalFolderDialog
                    {
                        s.finish_scan(scan, cx);
                    }
                });
            })
            .detach();
            cx.notify();
        }
    }
    fn finish_scan(&mut self, scan: Result<Scan, String>, cx: &mut Context<Self>) {
        self.project_ui.busy = false;
        self.external_sync_status = match scan {
            Ok(scan) => {
                let count = scan.files.len();
                let mut changed = 0;
                // A re-scan updates the listing and keeps the last seen body
                // available as an explicit alternative to changed files.
                if self.external_mount_path.as_ref() == Some(&scan.path) {
                    for rel in &scan.files {
                        if let Some(old) = self.external_mount.as_ref().and_then(|m| m.get(rel))
                            && let Some(new) = scan.mount.get(rel)
                            && (old.baseline_sha256 != new.baseline_sha256
                                || self.project_ui.stamps.get(rel) != scan.stamps.get(rel))
                        {
                            self.project_ui
                                .originals
                                .entry(rel.clone())
                                .or_insert_with(|| old.content.clone());
                        }
                    }
                    self.project_ui
                        .originals
                        .retain(|path, _| scan.files.binary_search(path).is_ok());
                    changed = self.project_ui.originals.len();
                } else {
                    self.project_ui.originals.clear();
                }
                self.external_files = scan.files;
                self.external_mount_path = Some(scan.path);
                self.external_mount = Some(scan.mount);
                self.project_ui.stamps = scan.stamps;
                format!(
                    "{count} {} · {changed} {}",
                    self.ui.text("files", "个文件"),
                    self.ui.text("changed", "个有改动")
                )
            }
            Err(e) => {
                let label = if self.external_mount.is_some() {
                    self.ui.text(
                        "Scan failed. Previous listing retained",
                        "扫描失败，已保留之前的列表",
                    )
                } else {
                    self.ui.text("Scan failed", "扫描失败")
                };
                let reason = match e.as_str() {
                    "Enter an absolute folder path" => self
                        .ui
                        .text("Enter an absolute folder path", "请输入文件夹绝对路径"),
                    "Not a regular file" => self.ui.text("Not a regular file", "文件不是普通文件"),
                    _ => e.as_str(),
                };
                format!("{label} · {reason}")
            }
        };
        cx.notify();
    }

    /// Verify identity on both sides of the content hash read. Detect edits
    /// even if a file manager preserved the original timestamp and length.
    fn inspect_import(&mut self, rel: &Path) -> Result<VersionChoice, String> {
        let root = self
            .external_mount_path
            .as_ref()
            .ok_or(self.ui.text("No folder attached", "尚未连接文件夹"))?;
        let mount = self
            .external_mount
            .as_mut()
            .ok_or(self.ui.text("No folder attached", "尚未连接文件夹"))?;
        let before = mount.get(rel).ok_or(self.ui.text(
            "File no longer mounted. Rescan the folder.",
            "文件已断开，请重新扫描文件夹。",
        ))?;
        let old = self
            .project_ui
            .originals
            .get(rel)
            .unwrap_or(&before.content)
            .clone();
        let stamp = Stamp::read(&root.join(rel)).map_err(|e| e.to_string())?;
        let change = mount.poll_external_change(rel).map_err(|e| e.to_string())?;
        if matches!(change, ExternalSyncEvent::RootUnavailable) {
            return Err(self.ui.text("Folder unavailable", "文件夹不可用").into());
        }
        let latest = match change {
            ExternalSyncEvent::ConflictDetected { disk_content, .. }
            | ExternalSyncEvent::ReloadedClean(disk_content) => disk_content,
            _ => mount
                .get(rel)
                .ok_or(self.ui.text("File no longer mounted", "文件已断开"))?
                .content
                .clone(),
        };
        if old != latest || self.project_ui.stamps.get(rel) != Some(&stamp) {
            self.project_ui
                .originals
                .entry(rel.to_owned())
                .or_insert_with(|| old.clone());
        }
        if Stamp::read(&root.join(rel)).map_err(|e| e.to_string())? != stamp {
            return Err(self
                .ui
                .text(
                    "File changed during read. Try again.",
                    "读取期间文件发生变化，请重试。",
                )
                .into());
        }
        // Show the first edited passage, even when a long introduction
        // is byte-identical between the two versions.
        let diff_start = old
            .char_indices()
            .zip(latest.chars())
            .take_while(|((_, a), b)| a == b)
            .last()
            .map_or(0, |((at, c), _)| at + c.len_utf8());
        let diff_start = old[..diff_start]
            .char_indices()
            .rev()
            .nth(11)
            .map_or(0, |(at, _)| at);
        Ok(VersionChoice {
            diff_start,
            path: rel.to_owned(),
            latest,
            old,
            stamp,
            target: self.active_group_id.clone(),
        })
    }
    fn import_error(&mut self, path: &Path, reason: &str, cx: &mut Context<Self>) {
        self.external_sync_status = format!(
            "{} · {} · {reason}",
            self.ui.text(
                "Cannot import. Rescan or reconnect",
                "无法导入，请重新扫描或连接"
            ),
            path.display()
        );
        self.status_banner = self.external_sync_status.clone();
        cx.notify();
    }

    fn import_copy(&mut self, choice: VersionChoice, previous: bool, cx: &mut Context<Self>) {
        if choice.target != self.active_group_id || self.has_child(cx) || !self.saved(cx) {
            self.import_error(
                &choice.path,
                self.ui.text(
                    "The destination or editor state changed",
                    "目标组或编辑状态已改变",
                ),
                cx,
            );
            return;
        }
        let text = if previous {
            &choice.old
        } else {
            &choice.latest
        };
        let snap = sanxiu_export::import_text_as_note(choice.target.clone(), text);
        let sid = snap.id.clone();
        if let Err(e) = self.store.create_sheet(snap, now_secs()) {
            self.import_error(&choice.path, &e.to_string(), cx);
            return;
        }
        self.project_ui
            .stamps
            .insert(choice.path.clone(), choice.stamp);
        self.project_ui.originals.remove(&choice.path);
        self.project_ui.pending = None;
        self.overlay = OverlayMode::None;
        self.prior_focus = None;
        self.sheet_filter_off();
        self.library_view = LibraryFilterView::Group(choice.target);
        self.refresh_lists();
        self.open_sheet(sid, cx);
        self.external_sync_status = format!(
            "{} · {}",
            if previous {
                self.ui
                    .text("Imported previous snapshot", "已导入旧快照副本")
            } else {
                self.ui.text("Imported disk copy", "已导入磁盘文件副本")
            },
            choice.path.display()
        );
        self.status_banner = self.external_sync_status.clone();
        cx.notify();
    }

    #[cfg(test)]
    pub(super) fn import_external_file_as_sheet(&mut self, rel: PathBuf, cx: &mut Context<Self>) {
        match self.inspect_import(&rel) {
            Ok(choice) => self.import_copy(choice, false, cx),
            Err(e) => self.import_error(&rel, &e, cx),
        }
    }

    fn request_import(&mut self, rel: PathBuf, w: &mut Window, cx: &mut Context<Self>) {
        if self.project_ui.busy {
            return;
        }
        if self.has_child(cx) || self.save_error.is_some() {
            self.import_error(
                &rel,
                self.ui
                    .text("Finish pending edits first", "请先处理未保存的编辑"),
                cx,
            );
            return;
        }
        self.after_save(w, cx, move |s, w, cx| {
            if s.overlay != OverlayMode::ExternalFolderDialog {
                return;
            }
            match s.inspect_import(&rel) {
                Ok(choice) if s.project_ui.originals.contains_key(&choice.path) => {
                    s.project_ui.pending = Some(choice);
                    s.project_ui.version = 0;
                    s.external_sync_status.clear();
                    w.focus(&s.shell_focus, cx);
                    cx.notify();
                }
                Ok(choice) => {
                    s.import_copy(choice, false, cx);
                    if s.overlay == OverlayMode::None {
                        s.focus_editor(w, cx);
                    }
                }
                Err(e) => s.import_error(&rel, &e, cx),
            }
        });
    }

    fn choose_version(&mut self, index: usize, w: &mut Window, cx: &mut Context<Self>) {
        let Some(choice) = self.project_ui.pending.take() else {
            return;
        };
        match index {
            0 => match self.inspect_import(&choice.path) {
                Ok(new) if new.stamp != choice.stamp || new.latest != choice.latest => {
                    self.project_ui.pending = Some(new);
                    self.external_sync_status = self
                        .ui
                        .text(
                            "File changed again. Review the new version.",
                            "文件再次变化，请重新确认新版。",
                        )
                        .into();
                }
                Ok(new) => self.import_copy(new, false, cx),
                Err(e) => {
                    self.import_error(&choice.path, &e, cx);
                    self.project_ui.pending = Some(choice);
                }
            },
            1 => self.import_copy(choice, true, cx),
            _ => {
                self.external_sync_status = self.ui.text("Import cancelled", "已取消导入").into();
                self.project_ui.selected = None;
                w.focus(&self.external_folder_input.read(cx).focus_handle(cx), cx);
            }
        }
        if self.overlay == OverlayMode::None {
            self.focus_editor(w, cx);
        }
        cx.notify();
    }

    pub(super) fn project_key(
        &mut self,
        key: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.overlay != OverlayMode::ExternalFolderDialog {
            return false;
        }
        if self.project_ui.pending.is_some() {
            match key {
                "escape" => self.choose_version(2, w, cx),
                "left" | "up" => self.project_ui.version = (self.project_ui.version + 2) % 3,
                "tab" | "right" | "down" => {
                    self.project_ui.version = (self.project_ui.version + 1) % 3
                }
                "enter" | "space" => self.choose_version(self.project_ui.version, w, cx),
                _ => {}
            }
            cx.notify();
            return true;
        }
        match key {
            "down" | "up" if !self.external_files.is_empty() && !self.project_ui.busy => {
                let len = self.external_files.len();
                self.project_ui.selected = Some(match self.project_ui.selected {
                    None if key == "down" => 0,
                    None => len - 1,
                    Some(i) if key == "down" => (i + 1) % len,
                    Some(i) => (i + len - 1) % len,
                });
                self.project_ui
                    .scroll
                    .scroll_to_item(self.project_ui.selected.unwrap_or_default());
                w.focus(&self.shell_focus, cx);
                cx.notify();
                true
            }
            "enter" => {
                if self.project_ui.busy {
                    return true;
                }
                if self.shell_focus.is_focused(w)
                    && let Some(path) = self
                        .project_ui
                        .selected
                        .and_then(|i| self.external_files.get(i))
                        .cloned()
                {
                    self.request_import(path, w, cx);
                } else {
                    self.scan_path(self.entered_path(cx), cx);
                }
                true
            }
            _ => false,
        }
    }

    /// Localize the stock group names only. User-created or renamed groups
    /// must keep the title the author chose, even if it matches a resource.
    pub(super) fn project_group_name<'a>(&self, group: &'a FolderNode) -> &'a str {
        if group.id.0 == "inbox" && group.name == "Inbox" {
            return self.ui.text("Inbox", "收件箱");
        }
        if let Some(layout) = group
            .parent_id
            .as_ref()
            .and_then(|id| self.project_layouts.get(id))
        {
            if layout.main_group_id == group.id && group.name == "笔记" {
                return self.ui.text("Notes", "笔记");
            }
            if layout.pending_group_id == group.id && group.name == "资料" {
                return self.ui.text("Sources", "资料");
            }
            if layout.templates_group_id == group.id && group.name == "练习" {
                return self.ui.text("Practice", "练习");
            }
            if layout.main_group_id == group.id && group.name == "正文" {
                return self.ui.text("Main", "正文");
            }
            if layout.pending_group_id == group.id && group.name == "Pending" {
                return self.ui.text("Pending", "待整理");
            }
            if layout.templates_group_id == group.id && group.name == "Templates" {
                return self.ui.text("Templates", "模板");
            }
        }
        &group.name
    }

    pub(super) fn render_projects(
        &self,
        mut lib_col: Root,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Root {
        let theme = self.theme();
        let focused = self.ui.library_focus.is_focused(window);
        let bg = |active| {
            if active {
                if focused {
                    theme.active_selection_bg
                } else {
                    theme.inactive_group_bg
                }
            } else {
                theme.bg_library
            }
        };
        let fg = |active| {
            if active && focused {
                theme.active_selection_fg
            } else {
                theme.fg_primary
            }
        };
        let id = |s: String| ElementId::Name(s.into());
        let mut children: HashMap<&FolderId, Vec<&FolderNode>> = HashMap::new();
        for g in &self.groups {
            if let Some(parent) = g.parent_id.as_ref() {
                children.entry(parent).or_default().push(g);
            }
        }
        lib_col = lib_col.child(
            div()
                .mt(px(6.))
                .pt(px(10.))
                .pb(px(2.))
                .pl(px(8.))
                .pr(px(4.))
                .border_t_1()
                .border_color(theme.hairline)
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_between()
                .text_xs()
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(theme.fg_muted)
                .child(self.ui.text("PROJECTS", "项目"))
                .child(
                    div()
                        .id("btn-add-project")
                        .group("btn-add-project")
                        .role(Role::Button)
                        .aria_label(self.ui.text("New study project", "新建学习项目"))
                        .w(px(22.))
                        .h(px(22.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(5.))
                        .cursor_pointer()
                        .hover(move |h| h.bg(theme.bg_button_hover))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|s, _, w, cx| s.open_new_project_dialog(w, cx)),
                        )
                        .child(
                            gpui_kit::svg()
                                .path("icons/plus.svg")
                                .size(px(14.))
                                .text_color(theme.fg_secondary)
                                .group_hover("btn-add-project", move |s| {
                                    s.text_color(theme.fg_primary)
                                }),
                        ),
                ),
        );
        for p in &self.projects {
            let layout = self.project_layouts.get(&p.id);
            let main = layout
                .map(|l| l.main_group_id.clone())
                .or_else(|| children.get(&p.id)?.first().map(|g| g.id.clone()));
            let rows = project_rows(&p.id, &children, &self.collapsed_groups);
            let has_children = !rows.is_empty();
            let visible = self.expanded_projects.contains(&p.id)
                || (!self.collapsed_groups.contains(&p.id)
                    && rows.iter().any(|(g, _, _)| g.id == self.active_group_id));
            let active = !visible
                && rows
                    .iter()
                    .any(|(g, _, _)| self.library_view == LibraryFilterView::Group(g.id.clone()));
            let pid = p.id.clone();
            let toggle = pid.clone();
            let copy = pid.clone();
            let copying = self.project_ui.copying.as_ref() == Some(&pid);
            let mut root = div()
                .id(id(format!("proj-{}", p.id.0)))
                .role(Role::TreeItem)
                .aria_label(p.name.clone())
                .when(has_children, |row| row.aria_expanded(visible))
                .aria_selected(active);
            if let Some(gid) = &main {
                root = self.group_drop(root, gid.clone(), cx);
            }
            root = root
                .pl(px(4.))
                .pr(px(4.))
                .py(px(3.))
                .min_h(px(32.))
                .flex_shrink_0()
                .flex()
                .gap(px(6.))
                .items_center()
                .rounded(px(6.))
                .bg(bg(active))
                .when(!active, |row| row.hover(|h| h.bg(theme.bg_button_hover)))
                .text_color(fg(active))
                .cursor_pointer()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |s, _, w, cx| {
                        w.focus(&s.ui.library_focus, cx);
                        s.collapsed_groups.remove(&pid);
                        s.expanded_projects.insert(pid.clone());
                        if let Some(gid) = main.clone() {
                            s.after_save(w, cx, move |s, _, cx| {
                                s.select_library_view(LibraryFilterView::Group(gid), cx)
                            });
                        }
                        cx.notify();
                    }),
                );
            let root_focused = active && focused;
            if has_children {
                root = root.child(
                    Self::disclosure_toggle(
                        format!("proj-exp-{}", p.id.0),
                        visible,
                        format!(
                            "{} · {}",
                            self.ui.text("Expand or collapse project", "展开或收起项目"),
                            p.name
                        ),
                        root_focused,
                        theme,
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |s, _, _, cx| {
                            cx.stop_propagation();
                            if visible {
                                s.expanded_projects.remove(&toggle);
                                s.collapsed_groups.insert(toggle.clone());
                            } else {
                                s.expanded_projects.insert(toggle.clone());
                                s.collapsed_groups.remove(&toggle);
                            }
                            cx.notify();
                        }),
                    ),
                );
            } else {
                root = root.child(Self::disclosure_spacer());
            }
            let label_debug = format!("proj-label-{}", p.id.0);
            let copy_group: gpui_kit::SharedString = format!("proj-copy-{}", p.id.0).into();
            let copy_icon_color = if root_focused {
                theme.active_selection_fg.opacity(0.85)
            } else {
                theme.fg_muted
            };
            let copy_icon_hover = if root_focused {
                theme.active_selection_fg
            } else {
                theme.fg_primary
            };
            root = root
                .child(
                    gpui_kit::svg()
                        .path(if visible && has_children {
                            "icons/folder-open.svg"
                        } else {
                            "icons/folder.svg"
                        })
                        .size(px(16.))
                        .text_color(if root_focused {
                            theme.active_selection_fg
                        } else {
                            theme.fg_secondary
                        }),
                )
                .child(
                    div()
                        .debug_selector(move || label_debug.clone())
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .child(p.name.clone()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(if root_focused {
                            theme.active_selection_fg.opacity(0.85)
                        } else {
                            theme.fg_muted
                        })
                        .child(p.sheet_count.to_string()),
                )
                .child(
                    div()
                        .id(id(format!("proj-copy-{}", p.id.0)))
                        .group(copy_group.clone())
                        .role(Role::Button)
                        .aria_label(format!(
                            "{} {}",
                            self.ui.text("Duplicate project", "复制项目"),
                            p.name
                        ))
                        .w(px(22.))
                        .h(px(22.))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(5.))
                        .text_xs()
                        .text_color(copy_icon_color)
                        .hover(move |h| h.bg(theme.bg_button_hover).text_color(copy_icon_hover))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |s, _, w, cx| {
                                cx.stop_propagation();
                                let pid = copy.clone();
                                s.after_save(w, cx, move |s, _, cx| s.copy_project(pid, cx));
                            }),
                        )
                        .when(copying, |button| button.child("…"))
                        .when(!copying, |button| {
                            button.child(
                                gpui_kit::svg()
                                    .path("icons/copy.svg")
                                    .size(px(13.))
                                    .text_color(copy_icon_color)
                                    .group_hover(copy_group, move |s| s.text_color(copy_icon_hover)),
                            )
                        }),
                );
            lib_col = lib_col.child(root);
            if !visible {
                continue;
            }
            if layout.is_none() {
                lib_col = lib_col.child(
                    div()
                        .pl(px(26.))
                        .text_xs()
                        .text_color(theme.warning)
                        .child(self.ui.text("Incomplete project layout", "项目结构不完整")),
                );
            }
            for (g, level, nested) in rows {
                let gid = g.id.clone();
                let indent = px(4. + 22. * level.min(8) as f32);
                let active = self.library_view == LibraryFilterView::Group(gid.clone());
                let collapsed = self.collapsed_groups.contains(&gid);
                if self.renaming_group.as_ref() == Some(&gid) {
                    lib_col = lib_col.child(
                        div()
                            .pl(indent)
                            .pr(px(4.))
                            .py(px(2.))
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(Self::disclosure_spacer())
                            .child(
                                gpui_kit::svg()
                                    .path("icons/folder.svg")
                                    .size(px(16.))
                                    .text_color(theme.fg_secondary),
                            )
                            .child(
                                div().min_w_0().flex_1().child(
                                    Input::new(&self.rename_input)
                                        .aria_label(self.ui.text("Group name", "组名")),
                                ),
                            )
                            .child(
                                div()
                                    .id("proj-rename-ok")
                                    .role(Role::Button)
                                    .aria_label(self.ui.text("Rename", "重命名"))
                                    .px(px(6.))
                                    .py(px(3.))
                                    .bg(theme.active_selection_bg)
                                    .text_color(theme.active_selection_fg)
                                    .rounded(px(4.))
                                    .cursor_pointer()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|s, _, w, cx| {
                                            s.commit_rename_group(cx);
                                            w.focus(&s.ui.library_focus, cx);
                                        }),
                                    )
                                    .child("✓"),
                            ),
                    );
                    continue;
                }
                let original = g.name.clone();
                let label = self.project_group_name(g);
                let core_group = g.parent_id.as_ref() == Some(&p.id);
                let menu = gid.clone();
                let toggle = gid.clone();
                let mut row = self
                    .group_drop(
                        div().id(id(format!("proj-group-{}", g.id.0))),
                        gid.clone(),
                        cx,
                    )
                    .role(Role::TreeItem)
                    .aria_label(label.to_owned())
                    .aria_selected(active)
                    .aria_level(level + 1)
                    .pl(indent)
                    .pr(px(4.))
                    .py(px(4.))
                    .min_h(px(32.))
                    .flex_shrink_0()
                    .rounded(px(6.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .bg(bg(active))
                    .when(!active, |row| row.hover(|h| h.bg(theme.bg_button_hover)))
                    .text_color(fg(active))
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |s, event: &gpui_kit::MouseDownEvent, w, cx| {
                            s.context_menu = None;
                            if event.click_count >= 2 {
                                s.begin_rename_group(gid.clone(), &original, w, cx);
                                return;
                            }
                            let target = gid.clone();
                            w.focus(&s.ui.library_focus, cx);
                            s.after_save(w, cx, move |s, _, cx| {
                                s.select_library_view(LibraryFilterView::Group(target), cx)
                            });
                        }),
                    );
                if !core_group {
                    let target = menu.clone();
                    row = row.on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |s, event: &gpui_kit::MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            s.context_menu = Some(ContextMenuState {
                                position: event.position,
                                target: ContextMenuTarget::Group(target.clone()),
                            });
                            cx.notify();
                        }),
                    );
                }
                if nested {
                    row = row.child(
                        Self::disclosure_toggle(
                            format!("proj-child-{}", g.id.0),
                            !collapsed,
                            format!(
                                "{} · {}",
                                self.ui.text("Toggle subgroups", "展开或收起子组"),
                                label
                            ),
                            active && self.ui.library_focus.is_focused(window),
                            theme,
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |s, _, _, cx| {
                                cx.stop_propagation();
                                if !s.collapsed_groups.remove(&toggle) {
                                    s.collapsed_groups.insert(toggle.clone());
                                }
                                cx.notify();
                            }),
                        ),
                    );
                } else {
                    row = row.child(Self::disclosure_spacer());
                }
                let label_debug = format!("proj-group-label-{}", g.id.0);
                let row_focused = active && focused;
                row = row
                    .child(
                        gpui_kit::svg()
                            .path(if nested && !collapsed {
                                "icons/folder-open.svg"
                            } else {
                                "icons/folder.svg"
                            })
                            .size(px(16.))
                            .text_color(if row_focused {
                                theme.active_selection_fg
                            } else {
                                theme.fg_secondary
                            }),
                    )
                    .child(
                        div()
                            .debug_selector(move || label_debug.clone())
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .child(label.to_owned()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(if row_focused {
                                theme.active_selection_fg.opacity(0.85)
                            } else {
                                theme.fg_muted
                            })
                            .child(g.sheet_count.to_string()),
                    );
                // Core project groups have fixed roles. Offer subgroup creation
                // without exposing the ordinary group deletion command.
                if core_group {
                    let add_group: gpui_kit::SharedString = format!("proj-add-{}", g.id.0).into();
                    let add_icon_color = if row_focused {
                        theme.active_selection_fg.opacity(0.85)
                    } else {
                        theme.fg_muted
                    };
                    let add_icon_hover = if row_focused {
                        theme.active_selection_fg
                    } else {
                        theme.fg_primary
                    };
                    row = row.child(
                        div()
                            .id(id(format!("proj-add-{}", g.id.0)))
                            .group(add_group.clone())
                            .role(Role::Button)
                            .aria_label(format!(
                                "{} · {}",
                                self.ui.text("New subgroup", "新建子组"),
                                label
                            ))
                            .w(px(22.))
                            .h(px(22.))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(5.))
                            .cursor_pointer()
                            .hover(move |h| {
                                h.bg(theme.bg_button_hover).text_color(add_icon_hover)
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |s, _, w, cx| {
                                    cx.stop_propagation();
                                    let target = menu.clone();
                                    s.after_save(w, cx, move |s, w, cx| {
                                        s.create_new_group(Some(target), w, cx)
                                    });
                                }),
                            )
                            .child(
                                gpui_kit::svg()
                                    .path("icons/plus.svg")
                                    .size(px(13.))
                                    .text_color(add_icon_color)
                                    .group_hover(add_group, move |s| s.text_color(add_icon_hover)),
                            ),
                    );
                }
                lib_col = lib_col.child(row);
            }
        }
        lib_col
    }

    pub(super) fn render_project_dialogs(
        &mut self,
        root: Root,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Root {
        if !matches!(
            self.overlay,
            OverlayMode::ExternalFolderDialog | OverlayMode::NewProjectDialog
        ) {
            return root;
        }
        let new = self.overlay == OverlayMode::NewProjectDialog;
        let t = self.theme();
        let tr = |en: &'static str, zh: &'static str| self.ui.text(en, zh);
        let width = f32::from(window.viewport_size().width);
        let height = f32::from(window.viewport_size().height);
        let panel_w = (width - 32.).max(200.).min(if new { 460. } else { 600. });
        let top = ((height - if new { 210. } else { 440. }) * 0.5).max(16.);
        let max_h = (height - top - 16.).max(150.);
        let compact = height <= 520. || width <= 700.;
        let chip = |id: &'static str, title: &'static str, active: bool| {
            div()
                .id(id)
                .role(Role::Button)
                .aria_label(title)
                .when(id == "project-close", |e| e.aria_keyshortcuts("Escape"))
                .when(id == "btn-proj-create", |e| e.aria_keyshortcuts("Enter"))
                .when(id.starts_with("import-"), |e| {
                    e.aria_selected(active)
                        .when(active, |el| el.aria_keyshortcuts("Enter Space"))
                })
                .text_xs()
                .rounded(px(6.))
                .px(px(9.))
                .py(px(5.))
                .flex_shrink_0()
                .cursor_pointer()
                .bg(if active {
                    t.active_selection_bg
                } else {
                    t.bg_button
                })
                .text_color(if active {
                    t.active_selection_fg
                } else {
                    t.fg_primary
                })
                .hover(move |h| if active { h } else { h.bg(t.bg_button_hover) })
                .child(title)
        };
        let row = || {
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .w_full()
                .flex_shrink_0()
        };
        let title = if new {
            tr("New study project", "新建学习项目")
        } else {
            tr("Import Markdown copies", "导入 Markdown 副本")
        };
        let mut panel = div()
            .id(if new {
                "floating-new-project"
            } else {
                "floating-external-folder"
            })
            .role(Role::Dialog)
            .aria_label(title)
            .absolute()
            .w(px(panel_w))
            .left(px((width - panel_w) * 0.5))
            .top(px(top))
            .max_h(px(max_h))
            .p(px(if compact { 12. } else { 16. }))
            .rounded(px(12.))
            .bg(t.bg_popover)
            .border_1()
            .border_color(t.border_popover)
            .shadow_md()
            .text_xs()
            .text_color(t.fg_primary)
            .flex()
            .flex_col()
            .gap(px(if compact { 7. } else { 10. }))
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                row()
                    .justify_between()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(
                        chip("project-close", tr("Close  Esc", "关闭  Esc"), false).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|s, _, w, cx| {
                                if s.project_ui.pending.is_some() {
                                    s.choose_version(2, w, cx);
                                } else {
                                    s.leave_overlay(w, cx);
                                }
                            }),
                        ),
                    ),
            );
        if new {
            panel = panel
                .child(
                    Input::new(&self.project_name_input).aria_label(tr("Project name", "项目名称")),
                )
                .child(div().text_color(t.fg_secondary).child(tr(
                    "Creates three groups · Sources, Notes and Practice",
                    "将创建「资料」「笔记」「练习」三个组",
                )));

            if !self.project_ui.error.is_empty() {
                panel = panel.child(
                    div()
                        .id("project-error")
                        .role(Role::Alert)
                        .aria_label(self.project_ui.error.clone())
                        .max_h(px(48.))
                        .overflow_y_scroll()
                        .text_color(if self.ui.contrast {
                            t.fg_primary
                        } else {
                            t.danger
                        })
                        .child(self.project_ui.error.clone()),
                );
            }
            panel = panel.child(
                row()
                    .justify_end()
                    .child(
                        chip("btn-proj-cancel", tr("Cancel", "取消"), false).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|s, _, w, cx| s.leave_overlay(w, cx)),
                        ),
                    )
                    .child(
                        chip(
                            "btn-proj-create",
                            tr("Create project  ↵", "创建项目  ↵"),
                            true,
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|s, _, w, cx| s.confirm_project_from_dialog(w, cx)),
                        ),
                    ),
            );
        } else {
            let group = self
                .groups
                .iter()
                .find(|g| g.id == self.active_group_id)
                .map(|g| self.project_group_name(g))
                .unwrap_or_default();
            panel = panel.child(div().text_color(t.fg_secondary).child(format!(
                "{} · {group}",
                tr(
                    "Copies only, no sync. Destination",
                    "仅导入副本，不会同步。目标组"
                )
            )));
            if let Some(choice) = self.project_ui.pending.as_ref() {
                panel = panel.child(div().text_sm().child(format!(
                    "{} · {}",
                    tr("File changed", "文件已变化"),
                    choice.path.display()
                )));
                for (i, (id, label, text)) in [
                    (
                        "import-current",
                        tr("Import latest", "导入新版"),
                        &choice.latest,
                    ),
                    (
                        "import-snapshot",
                        tr("Import earlier snapshot", "导入旧快照"),
                        &choice.old,
                    ),
                ]
                .into_iter()
                .enumerate()
                {
                    let snippet = text[choice.diff_start..]
                        .chars()
                        .take(150)
                        .collect::<String>()
                        .replace(['\n', '\t'], " ");
                    panel = panel.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .flex_shrink_0()
                            .child(
                                row()
                                    .child(
                                        chip(id, label, self.project_ui.version == i)
                                            .aria_description(format!(
                                                "{} {} · {snippet}",
                                                text.len(),
                                                tr("bytes", "字节")
                                            ))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |s, _, w, cx| {
                                                    s.choose_version(i, w, cx)
                                                }),
                                            ),
                                    )
                                    .child(format!("{} {}", text.len(), tr("bytes", "字节"))),
                            )
                            .child(div().truncate().text_color(t.fg_secondary).child(snippet)),
                    );
                }
                panel = panel.child(
                    row().justify_end().child(
                        chip(
                            "import-cancel",
                            tr("Cancel", "取消"),
                            self.project_ui.version == 2,
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|s, _, w, cx| s.choose_version(2, w, cx)),
                        ),
                    ),
                );
            } else {
                panel = panel.child(
                    row()
                        .child(
                            div().flex_1().min_w_0().child(
                                Input::new(&self.external_folder_input)
                                    .aria_label(tr("Markdown folder path", "Markdown 文件夹路径")),
                            ),
                        )
                        .child(
                            chip("btn-ext-attach", tr("Attach", "连接"), true).on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|s, _, _, cx| s.scan_path(s.entered_path(cx), cx)),
                            ),
                        )
                        .when(self.external_mount.is_some(), |r| {
                            r.child(
                                chip("btn-ext-rescan", tr("Rescan", "重新扫描"), false)
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|s, _, _, cx| s.rescan_external_folder(cx)),
                                    ),
                            )
                        }),
                );
                if let Some(path) = &self.external_mount_path {
                    panel = panel.child(
                        row()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(t.fg_secondary)
                                    .child(path.display().to_string()),
                            )
                            .child(
                                chip("btn-ext-detach", tr("Disconnect", "断开"), false)
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|s, _, _, cx| {
                                            s.project_ui.request += 1;
                                            s.project_ui.busy = false;
                                            s.project_ui.selected = None;
                                            s.project_ui.stamps.clear();
                                            s.project_ui.originals.clear();
                                            s.external_files.clear();
                                            s.external_mount = None;
                                            s.external_mount_path = None;
                                            s.external_sync_status =
                                                s.ui.text(
                                                    "Disconnected. Imported copies are unchanged.",
                                                    "已断开连接，已导入的副本不受影响。",
                                                )
                                                .into();
                                            cx.notify();
                                        }),
                                    ),
                            ),
                    );
                }
                let mut list = div()
                    .id("ext-files-scroll")
                    .role(Role::Group)
                    .aria_label(tr("Markdown files", "Markdown 文件"))
                    .aria_description(tr(
                        "Choose a file with the arrow keys and press Enter to import",
                        "按上下方向键选择文件，按回车导入",
                    ))
                    .max_h(px((max_h - 210.).clamp(92., 230.)))
                    .track_scroll(&self.project_ui.scroll)
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(px(4.));
                if self.external_files.is_empty() {
                    list = list.child(div().p(px(8.)).text_color(t.fg_muted).child(tr(
                        "Attach a folder containing .md files.",
                        "请选择含 .md 文件的目录。",
                    )));
                }
                for (i, path) in self.external_files.iter().enumerate() {
                    let active = self.project_ui.selected == Some(i);
                    let rel = path.clone();
                    let changed = self.project_ui.originals.contains_key(path);
                    list = list.child(
                        div()
                            .id(("ext-file", i))
                            .role(Role::Button)
                            .aria_label(format!("{} {}", tr("Import", "导入"), path.display()))
                            .aria_selected(active)
                            .when(changed, |el| {
                                el.aria_description(tr(
                                    "File changed. Review versions before import.",
                                    "文件已变化，导入前请选择版本。",
                                ))
                            })
                            .rounded(px(6.))
                            .py(px(7.))
                            .px(px(9.))
                            .flex_shrink_0()
                            .cursor_pointer()
                            .bg(if active {
                                t.active_selection_bg
                            } else {
                                t.bg_button
                            })
                            .text_color(if active {
                                t.active_selection_fg
                            } else {
                                t.fg_primary
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |s, _, w, cx| {
                                    s.project_ui.selected = Some(i);
                                    s.request_import(rel.clone(), w, cx);
                                }),
                            )
                            .child(
                                row()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .child(path.display().to_string()),
                                    )
                                    .child(if changed {
                                        tr("Changed  ›", "已变化  ›")
                                    } else {
                                        tr("Import  ›", "导入  ›")
                                    }),
                            ),
                    );
                }
                panel = panel.child(list);
            }
            if !self.external_sync_status.is_empty() {
                panel = panel.child(
                    div()
                        .id("ext-status")
                        .role(Role::Status)
                        .aria_label(self.external_sync_status.clone())
                        .max_h(px(48.))
                        .overflow_y_scroll()
                        .text_color(t.fg_secondary)
                        .child(self.external_sync_status.clone()),
                );
            }
        }
        root.child(panel.overflow_y_scroll())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{interaction::setup, output::with_workspace};
    use gpui_kit::TestAppContext;
    use std::fs;

    #[gpui_kit::test]
    fn changed_import_offers_both_versions_and_rechecks_on_confirmation(cx: &mut TestAppContext) {
        with_workspace(cx, |s, w, cx| {
            let root = s.data_root.join("incoming");
            fs::create_dir(&root).unwrap();
            let path = root.join("笔记.md");
            let rel = PathBuf::from("笔记.md");
            fs::write(&path, "快照").unwrap();
            s.open_external_folder_dialog(w, cx);
            s.external_folder_input
                .update(cx, |i, cx| i.set_value(root.display().to_string(), w, cx));
            s.mount_external_folder(cx);
            let previous = s.sheets.len();
            fs::write(&path, "第二版").unwrap();
            s.request_import(rel.clone(), w, cx);
            assert_eq!(s.sheets.len(), previous);
            assert_eq!(s.project_ui.pending.as_ref().unwrap().latest, "第二版");
            s.project_key("escape", w, cx);
            assert_eq!(s.overlay, OverlayMode::ExternalFolderDialog);
            assert_eq!(s.sheets.len(), previous);
            s.request_import(rel.clone(), w, cx);
            fs::write(&path, "第三版").unwrap();
            s.project_key("enter", w, cx);
            assert_eq!(s.sheets.len(), previous);
            let choice = s.project_ui.pending.as_ref().unwrap();
            assert_eq!((&choice.latest[..], &choice.old[..]), ("第三版", "快照"));
            s.project_key("right", w, cx);
            s.project_key("enter", w, cx);
            assert_eq!(s.editor_session.read(cx).snapshot.text_string(), "快照");
            assert!(s.editor_session.read(cx).focus_handle.is_focused(w));
            assert_eq!(fs::read_to_string(&path).unwrap(), "第三版");
            assert_eq!(s.overlay, OverlayMode::None);
            s.open_external_folder_dialog(w, cx);
            fs::write(&path, "第四版").unwrap();
            s.request_import(rel.clone(), w, cx);
            s.project_key("enter", w, cx);
            assert_eq!(s.editor_session.read(cx).snapshot.text_string(), "第四版");
            s.open_external_folder_dialog(w, cx);
            fs::remove_file(&path).unwrap();
            s.request_import(rel, w, cx);
            assert!(!s.external_sync_status.is_empty());
            assert_eq!(s.sheets.len(), previous + 2);
            assert_eq!(s.overlay, OverlayMode::ExternalFolderDialog);
        });
    }

    #[gpui_kit::test]
    fn project_tree_copy_opens_matching_nested_sheet(cx: &mut TestAppContext) {
        let (workspace, v, _root) = setup(cx);
        let source = v.update(|w, c| {
            workspace.update(c, |s, c| {
                s.open_new_project_dialog(w, c);
                s.confirm_project_from_dialog(w, c);
                assert!(s.editor_session.read(c).focus_handle.is_focused(w));
                let pid = s.projects[0].id.clone();
                let mut parent = s.active_group_id.clone();
                for name in ["一层", "二层"] {
                    let gid = FolderId(uuid::Uuid::new_v4().to_string());
                    s.repo
                        .create_group(gid.clone(), name, Some(parent))
                        .unwrap();
                    parent = gid;
                }
                let target = NoteId::generate();
                s.store
                    .create_sheet(
                        NoteSnapshot::new(target.clone(), parent.clone(), "深层原稿"),
                        now_secs(),
                    )
                    .unwrap();
                s.select_library_view(LibraryFilterView::Group(parent), c);
                assert_eq!(s.active_sheet_id, Some(target.clone()));
                s.copy_project(pid, c);
                target
            })
        });
        v.run_until_parked();
        v.update(|_, c| {
            let s = workspace.read(c);
            assert_eq!(s.projects.len(), 2);
            let snapshot = &s.editor_session.read(c).snapshot;
            assert_ne!(snapshot.id, source);
            assert_eq!(snapshot.text_string(), "深层原稿");
            let mut children: HashMap<&FolderId, Vec<&FolderNode>> = HashMap::new();
            for g in &s.groups {
                if let Some(parent) = &g.parent_id {
                    children.entry(parent).or_default().push(g);
                }
            }
            let levels = s
                .projects
                .iter()
                .flat_map(|p| project_rows(&p.id, &children, &s.collapsed_groups))
                .filter(|(g, _, _)| g.id == s.active_group_id)
                .map(|(_, depth, _)| depth)
                .collect::<Vec<_>>();
            assert_eq!(levels, vec![3]);
        });
    }

    #[gpui_kit::test]
    fn background_rescan_retains_old_copy_and_reports_read_errors(cx: &mut TestAppContext) {
        let (workspace, v, _root) = setup(cx);
        let folder = v.update(|w, c| {
            workspace.update(c, |s, c| {
                let folder = s.data_root.join("external");
                fs::create_dir(&folder).unwrap();
                fs::write(folder.join("f.md"), "v1").unwrap();
                s.open_external_folder_dialog(w, c);
                s.external_folder_input
                    .update(c, |i, c| i.set_value(folder.display().to_string(), w, c));
                s.project_key("enter", w, c);
                folder
            })
        });
        v.run_until_parked();
        fs::write(folder.join("f.md"), "v2").unwrap();
        v.update(|_, c| workspace.update(c, |s, c| s.rescan_external_folder(c)));
        v.run_until_parked();
        v.update(|w, c| {
            workspace.update(c, |s, c| {
                assert_eq!(s.project_ui.originals.get(Path::new("f.md")).unwrap(), "v1");
                s.project_key("down", w, c);
                s.project_key("enter", w, c);
                assert_eq!(s.project_ui.pending.as_ref().unwrap().latest, "v2");
                s.choose_version(2, w, c);
                fs::write(folder.join("bad.md"), [0xff, 0xff]).unwrap();
                s.rescan_external_folder(c);
            })
        });
        v.run_until_parked();
        v.update(|_, c| {
            let s = workspace.read(c);
            assert_eq!(s.external_files, vec![PathBuf::from("f.md")]);
            assert!(!s.external_sync_status.is_empty());
            assert!(!s.project_ui.busy);
        });
    }

    #[gpui_kit::test]
    fn project_keyboard_returns_to_new_editor(cx: &mut TestAppContext) {
        let (workspace, v, _root) = setup(cx);
        v.update(|w, c| workspace.update(c, |s, c| s.open_new_project_dialog(w, c)));
        v.run_until_parked();
        v.simulate_keystrokes("enter");
        v.run_until_parked();
        v.update(|w, c| {
            let s = workspace.read(c);
            assert_eq!(s.overlay, OverlayMode::None);
            assert!(s.editor_session.read(c).focus_handle.is_focused(w));
            assert_eq!(s.projects.len(), 1);
            let project = &s.projects[0].id;
            let groups: Vec<_> = s
                .groups
                .iter()
                .filter(|g| g.parent_id.as_ref() == Some(project))
                .collect();
            assert_eq!(
                groups.iter().map(|g| g.name.as_str()).collect::<Vec<_>>(),
                ["资料", "笔记", "练习"]
            );
            assert_eq!(s.active_group_id, groups[1].id);
            assert_eq!(groups[1].sheet_count, 1);
            assert_eq!(s.editor_session.read(c).snapshot.text_string(), "");
        });
    }
    #[gpui_kit::test]
    fn import_keyboard_can_choose_previous_snapshot(cx: &mut TestAppContext) {
        let (workspace, v, _root) = setup(cx);
        let path = v.update(|w, c| {
            workspace.update(c, |s, c| {
                let folder = s.data_root.join("external");
                fs::create_dir(&folder).unwrap();
                fs::write(folder.join("f.md"), "before").unwrap();
                s.open_external_folder_dialog(w, c);
                s.external_folder_input
                    .update(c, |i, c| i.set_value(folder.display().to_string(), w, c));
                folder.join("f.md")
            })
        });
        v.run_until_parked();
        v.simulate_keystrokes("enter");
        v.run_until_parked();
        fs::write(path, "after").unwrap();
        v.simulate_keystrokes("down enter");
        v.run_until_parked();
        v.update(|_, c| assert!(workspace.read(c).project_ui.pending.is_some()));
        v.simulate_keystrokes("right enter");
        v.run_until_parked();
        v.update(|w, c| {
            let s = workspace.read(c);
            assert_eq!(s.overlay, OverlayMode::None);
            assert_eq!(s.editor_session.read(c).snapshot.text_string(), "before");
            assert!(s.editor_session.read(c).focus_handle.is_focused(w));
        });
    }
}
