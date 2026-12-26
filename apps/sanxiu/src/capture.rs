//! Local reading workspace. It owns the visible surface while open, so
//! commands never fall back to the note editor behind a read-only article.
use super::*;
use gpui_kit::{
    AnyElement, Div, ScrollHandle, Stateful,
    component::input::{InputEvent, Textarea, TextareaState},
};
use std::time::Duration;
use sanxiu_store::capture::{
    Anchor, Article, Block, CaptureInput, CaptureStore, Filter, Selection as Span, Summary,
};
use sanxiu_store::schema::StoreError;
mod bridge;
mod collect;
pub(super) mod command;
mod compose;
mod details;
mod quote;
mod reader;
mod view;

type Row = Stateful<Div>;
const PAGE_SIZE: usize = 80;
fn event_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}
fn scope(s: &Summary) -> String {
    let label = match s.scope.as_str() {
        "link" => "仅链接 · 需联网",
        "selection" => "已存选段",
        "full" => "正文已离线",
        "preview" => "仅存预览",
        _ => "已存部分",
    };
    if s.missing_images > 0 {
        format!("{label} · 缺 {} 图", s.missing_images)
    } else if s.saved_images > 0 {
        format!("{label} · {} 图", s.saved_images)
    } else {
        label.into()
    }
}
fn platform(p: &str) -> &'static str {
    match p {
        "x" => "X",
        "weibo" => "微博",
        "substack" => "Substack",
        _ => "网页",
    }
}
fn short(s: &str, n: usize) -> String {
    let mut it = s.chars();
    let mut t = it
        .by_ref()
        .take(n)
        .collect::<String>()
        .replace(['\n', '\r', '\t'], " ");
    if it.next().is_some() {
        t.push('…')
    }
    t
}
// The list uses the beginning of untitled material as a display title.
// It isn't citation metadata and can contain unselected text by another author.
fn inferred_title(a: &Article) -> bool {
    let title = &a.summary.title;
    title.is_empty()
        || *title == a.summary.url
        || a.blocks
            .iter()
            .find(|b| !matches!(b.kind.as_str(), "gap" | "image") && !b.text.trim().is_empty())
            .is_some_and(|b| {
                b.kind != "heading"
                    && b.text.trim().chars().take(96).collect::<String>().trim() == title
            })
}
// Keep source metadata separate from the speaker of each quoted passage,
// even when only the repost was collected and the original is unavailable.
fn attribution(a: &Article) -> (String, String) {
    let s = &a.summary;
    let mut author = s.author.clone();
    let mut date = s.published.clone();
    if a.blocks.iter().any(|b| {
        b.kind == "post"
            && (b.relation == "repost" || (b.relation == "original" && b.author == s.author))
    }) {
        if !author.is_empty() {
            author = format!("原帖作者 {author}");
        }
        if !date.is_empty() {
            date = format!("原帖发布于 {date}");
        }
    }
    (author, date)
}
#[derive(Default, PartialEq, Eq, Clone, Copy)]
enum Page {
    #[default]
    Inbox,
    Read,
    Collect,
    Compose,
    Details,
    Notes,
}
#[derive(Default)]
pub(super) struct Panel {
    timer: Option<gpui_kit::Task<()>>,
    pub(super) writing: bool,
    db: Option<CaptureStore>,
    query: Option<Entity<InputState>>,
    comment: Option<Entity<InputState>>,
    form: Option<collect::Form>,
    draft: Option<compose::Draft>,
    page: Page,
    view: Filter,
    rows: Vec<Summary>,
    has_next: bool,
    resume: Option<Summary>,
    source_url: Option<Entity<InputState>>,
    current: Option<Arc<Article>>,
    marks: Vec<Anchor>,
    versions: Vec<Summary>,
    images: HashMap<String, PathBuf>,
    image_cache: Option<Entity<gpui_kit::RetainAllImageCache>>,
    lines: std::rc::Rc<reader::Lines>,
    selected: usize,
    list: ScrollHandle,
    scroll: ScrollHandle,
    pub(super) status: String,
    sequence: u64,
    cancel: Option<Arc<AtomicBool>>,
    loading: bool,
    keep_unread: bool,
    selection: Vec<Span>,
    mouse: Option<(usize, usize)>,
    split: bool,
    immersive: bool,
    large: bool,
    size: f32,
    confirm: Option<&'static str>,
    target: Option<attachments::Target>,
    last_event: Option<String>,
    jump_from: Option<usize>,
    fullscreen_image: Option<PathBuf>,
    launched_from_note: bool,
    open_pending: Option<(String, String)>,
    projects: Vec<(String, String)>,
    note_rows: Vec<NoteSummary>,
    note_filter: Option<Entity<InputState>>,
    filter_author: bool,
    bound: bool,
    rename: Option<Entity<InputState>>,
    find: Option<Entity<InputState>>,
    citations: Vec<Anchor>,
    backlinks: Option<Vec<sanxiu_store::note_links::Destination>>,
    related: Vec<Summary>,
    suggestions: Vec<Summary>,
}
impl Panel {
    fn db(&self) -> CaptureStore {
        self.db.as_ref().expect("initialized reader").clone()
    }
    fn article(&self) -> Arc<Article> {
        self.current.as_ref().expect("open article").clone()
    }
    fn release_page(&mut self) {
        self.images.clear();
        self.image_cache = None;
        self.lines = Default::default();
    }
    fn filtered(&self) -> bool {
        self.view.history
            || !self.view.query.is_empty()
            || !self.view.project.is_empty()
            || !self.view.view.is_empty()
            || !self.view.platform.is_empty()
            || self.view.offset != 0
    }
    fn reset_task(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel.store(true, Ordering::Release)
        }
        self.sequence += 1;
        self.loading = false;
    }
    fn select(&mut self, ranges: Vec<Span>) {
        if let Some(r) = ranges.first() {
            self.scroll.scroll_to_top_of_item(r.block + 1);
            self.lines.seek(r.block, r.start, true);
        }
        self.selection = ranges;
    }
}
impl WriterWorkspace {
    pub(super) fn start_capture_timer(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.store.is_read_only() {
            return;
        }
        self.capture.timer = Some(cx.spawn_in(w, async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(650))
                    .await;
                let Ok(true) = this.read_with(cx, |s, _| {
                    !s.capture.writing && !s.sync.busy() && !s.waiting_for_save
                }) else {
                    if this.upgrade().is_none() {
                        break;
                    }
                    continue;
                };
                if !cx.background_spawn(async { bridge::pending() }).await {
                    continue;
                }
                let Some((root, store, generation)) = this
                    .update(cx, |s, _| {
                        if !bridge::bound(&s.data_root) {
                            return None;
                        }
                        s.capture.writing = true;
                        Some((s.data_root.clone(), s.store.clone(), s.generation))
                    })
                    .ok()
                    .flatten()
                else {
                    continue;
                };
                let report = cx
                    .background_spawn(async move {
                        let _lease = store;
                        bridge::drain(&root).map_err(|e| e.to_string())
                    })
                    .await;
                let _ = cx.update(|w, cx| {
                    this.update(cx, |s, cx| {
                        if s.generation != generation {
                            return;
                        }
                        s.capture.writing = false;
                        match report {
                            Ok(r) if r.failed + r.committed > 0 => {
                                let msg = format!(
                                    "浏览器剪藏 · 完成 {} · 未存 {}",
                                    r.committed, r.failed
                                );
                                s.status_banner = msg.clone();
                                s.capture.status = msg;
                                if let Some(id) = r.open {
                                    if s.overlay == OverlayMode::None
                                        && !s.has_child(cx)
                                        && !s.sync.blocking()
                                    {
                                        s.capture.open_pending = Some(id);
                                        s.after_save(w, cx, Self::open_captures);
                                    } else {
                                        s.capture.open_pending = Some(id)
                                    }
                                }
                                if s.overlay == OverlayMode::Capture
                                    && s.capture.page == Page::Inbox
                                {
                                    s.reload_captures(cx);
                                    if s.capture.page == Page::Inbox
                                        && let Some((id, revision)) = s.capture.open_pending.take()
                                    {
                                        s.read_capture(&id, Some(revision), vec![], w, cx)
                                    }
                                }
                                s.invalidate_quick_open();
                                cx.notify()
                            }
                            Err(_) => {
                                s.status_banner = "浏览器剪藏尚未入库，请检查文库和队列权限".into();
                                cx.notify()
                            }
                            _ => {}
                        }
                    })
                });
            }
        }));
    }

    pub(crate) fn open_capture_hit(
        &mut self,
        row: Summary,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.leave_overlay(w, cx);
        self.after_save(w, cx, move |s, w, cx| {
            s.open_captures(w, cx);
            if s.overlay == OverlayMode::Capture {
                s.read_capture(
                    &row.source_id,
                    Some(row.revision_id),
                    row.hit.into_iter().collect(),
                    w,
                    cx,
                )
            }
        })
    }
    pub(super) fn open_captures(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.has_child(cx) || self.store.is_read_only() || self.sync.blocking() {
            return;
        }
        match CaptureStore::open(&self.data_root) {
            Ok(db) => self.capture.db = Some(db),
            Err(e) => {
                self.status_banner = e.to_string();
                cx.notify();
                return;
            }
        }
        self.capture.target = attachments::Target::new(
            self,
            self.target_editor_session(self.active_editor_pane),
            cx,
        );
        self.enter_overlay(OverlayMode::Capture, w, cx);
        self.capture.bound = bridge::bound(&self.data_root);
        self.capture.page = Page::Inbox;
        self.capture.launched_from_note = false;
        self.capture.status.clear();
        self.capture.confirm = None;
        self.capture.size = self.capture.size.max(16.);
        self.capture.projects = self
            .projects
            .iter()
            .filter(|p| self.project_layouts.get(&p.id).is_some_and(|l| l.is_study))
            .map(|p| (p.id.0.clone(), p.name.clone()))
            .collect();
        if !self
            .capture
            .projects
            .iter()
            .any(|(id, _)| *id == self.capture.view.project)
        {
            self.capture.view.project.clear()
        }
        if self.capture.query.is_none() {
            let query =
                cx.new(|cx| InputState::new(w, cx).placeholder("搜索标题、作者、正文、短评"));
            cx.subscribe(&query, |s, _, e: &InputEvent, cx| {
                if matches!(e, InputEvent::Change)
                    && s.overlay == OverlayMode::Capture
                    && s.capture.page == Page::Inbox
                {
                    s.capture.view.offset = 0;
                    s.reload_captures(cx);
                }
            })
            .detach();
            self.capture.query = Some(query);
            self.capture.source_url = Some(cx.new(|cx| {
                InputState::new(w, cx).placeholder("补充原文网址 · 只记录地址，不联网下载")
            }));
            self.capture.rename =
                Some(cx.new(|cx| InputState::new(w, cx).placeholder("新的显示标题")));
            self.capture.find =
                Some(cx.new(|cx| InputState::new(w, cx).placeholder("查找文中原句")));
            self.capture.comment =
                Some(cx.new(|cx| InputState::new(w, cx).placeholder("给选段加一句短评（可选）")));
            let notes = cx.new(|cx| InputState::new(w, cx).placeholder("搜索要引用到的笔记"));
            cx.subscribe(&notes, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify()
                }
            })
            .detach();
            self.capture.note_filter = Some(notes);
        }
        self.reload_captures(cx);
        if let Some((id, revision)) = self.capture.open_pending.take() {
            self.read_capture(&id, Some(revision), vec![], w, cx)
        }
    }
    pub(super) fn end_capture(&mut self, _cx: &mut Context<Self>) {
        self.capture_progress();
        self.capture.reset_task();
        self.capture.split = false;
        self.capture.immersive = false;
        self.capture.current = None;
        self.capture.draft = None;
        self.capture.marks.clear();
        self.capture.rows.clear();
        self.capture.resume = None;
        self.capture.note_rows.clear();
        self.capture.release_page();
        self.capture.versions.clear();
        self.capture.citations.clear();
        self.capture.mouse = None;
        self.capture.backlinks = None;
        self.capture.selection.clear();
        self.capture.target = None;
        self.capture.fullscreen_image = None;
        self.capture.db = None;
    }
    fn reload_captures(&mut self, cx: &mut Context<Self>) {
        let p = &mut self.capture;
        let returning = p
            .current
            .take()
            .map(|a| (a.summary.source_id.clone(), a.summary.revision_id.clone()));
        p.reset_task();
        p.release_page();
        p.view.query = p.query.as_ref().unwrap().read(cx).value().trim().to_owned();
        // One look-ahead row distinguishes a full last page from another page.
        p.view.limit = PAGE_SIZE + 1;
        let recent = (!p.filtered()).then(|| self.navigation.recent_captures.clone());
        p.resume = None;
        p.has_next = false;
        let filter = p.view.clone();
        let seq = p.sequence;
        let generation = self.generation;
        p.loading = true;
        let db = p.db();
        let cancel = Arc::new(AtomicBool::new(false));
        p.cancel = Some(cancel.clone());
        let job = cx.background_spawn(async move {
            let rows = db.list_cancellable(&filter, cancel.clone())?;
            let resume = if let Some(ids) = recent
                && !cancel.load(Ordering::Acquire)
            {
                db.resume(&ids)?
            } else {
                None
            };
            Ok::<_, StoreError>((rows, resume))
        });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |s, cx| {
                let p = &mut s.capture;
                if s.generation != generation || seq != p.sequence {
                    return;
                }
                p.loading = false;
                match result {
                    Ok((mut rows, resume)) => {
                        if rows.is_empty() && p.view.offset > 0 {
                            p.view.offset = p.view.offset.saturating_sub(PAGE_SIZE);
                            s.reload_captures(cx);
                            return;
                        }
                        p.has_next = rows.len() > PAGE_SIZE;
                        rows.truncate(PAGE_SIZE);
                        p.resume = resume;
                        p.selected = returning
                            .and_then(|(source, revision)| {
                                rows.iter()
                                    .position(|r| {
                                        r.source_id == source && r.revision_id == revision
                                    })
                                    .or_else(|| rows.iter().position(|r| r.source_id == source))
                            })
                            .unwrap_or_default();
                        p.rows = rows;
                        p.list.scroll_to_item(p.selected)
                    }
                    Err(e) => {
                        p.rows.clear();
                        p.status = e.to_string()
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify()
    }
    pub(super) fn capture_progress(&mut self) {
        let p = &mut self.capture;
        if p.page != Page::Read || p.loading || p.keep_unread {
            return;
        }
        if let Some(a) = &p.current {
            let i = p
                .scroll
                .top_item()
                .saturating_sub(1)
                .min(a.blocks.len().saturating_sub(1));
            if !a.summary.trashed
                && !a.blocks.is_empty()
                && (i > 0 || !p.selection.is_empty() || p.scroll.offset().y < px(-32.))
            {
                let state = if a.summary.state == "read" {
                    "read"
                } else {
                    "reading"
                };
                if let Err(e) = p.db().set_progress_at(
                    &a.summary.source_id,
                    &a.summary.revision_id,
                    state,
                    i,
                    reader::boundary(&a.blocks[i].text, p.lines.offset(i)),
                ) {
                    self.status_banner = e.to_string()
                } else if state == "reading" {
                    let recent = &mut self.navigation.recent_captures;
                    recent.retain(|id| *id != a.summary.source_id);
                    recent.insert(0, a.summary.source_id.clone());
                    recent.truncate(20);
                }
            }
        }
    }
    fn select_capture(&mut self, index: usize, w: &mut Window, cx: &mut Context<Self>) {
        if self.capture.loading {
            return;
        }
        if let Some(row) = self.capture.rows.get(index).cloned() {
            self.capture.selected = index;
            self.read_capture(
                &row.source_id,
                Some(row.revision_id),
                row.hit.into_iter().collect(),
                w,
                cx,
            );
        }
    }
    fn read_capture(
        &mut self,
        id: &str,
        rev: Option<String>,
        ranges: Vec<Span>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.capture_progress();
        let db = self.capture.db();
        let id = id.to_string();
        self.capture.reset_task();
        self.capture.loading = true;
        self.capture.keep_unread = false;
        self.capture.page = Page::Read;
        self.capture
            .source_url
            .as_ref()
            .unwrap()
            .update(cx, |i, cx| i.set_value("", w, cx));
        self.capture
            .rename
            .as_ref()
            .unwrap()
            .update(cx, |i, cx| i.set_value("", w, cx));
        self.capture
            .find
            .as_ref()
            .unwrap()
            .update(cx, |i, cx| i.set_value("", w, cx));
        self.capture.current = None;
        self.capture.status.clear();
        self.capture.confirm = None;
        self.capture.mouse = None;
        self.capture.filter_author = false;
        self.capture.jump_from = None;
        self.capture.release_page();
        self.capture.scroll = ScrollHandle::new();
        self.capture.selection.clear();
        self.capture
            .comment
            .as_ref()
            .unwrap()
            .update(cx, |i, cx| i.set_value("", w, cx));
        w.focus(&self.shell_focus, cx);
        let gen_id = self.generation;
        let seq = self.capture.sequence;
        let resolved = ranges.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        self.capture.cancel = Some(cancel.clone());
        let job = cx.background_spawn(async move {
            let ranges = resolved;
            let (article, images) = db.get_for_reading(&id, rev.as_deref(), &cancel)?;
            if ranges.iter().any(|r| {
                !article.blocks.get(r.block).is_some_and(|b| {
                    b.kind != "gap"
                        && r.start < r.end
                        && r.end <= b.text.len()
                        && sanxiu_core::coords::is_grapheme_boundary(&b.text, r.start)
                        && sanxiu_core::coords::is_grapheme_boundary(&b.text, r.end)
                })
            }) {
                return Err(StoreError::IntegrityFailed(
                    "原句位置无法核对，请重新选择".into(),
                ));
            }
            let versions = db.revisions(&id)?;
            let marks = db.marks(&id)?;
            let citations = db.citations(&id)?;
            Ok::<_, StoreError>((article, versions, marks, citations, images))
        });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |s, cx| {
                let p = &mut s.capture;
                if gen_id != s.generation || seq != p.sequence {
                    return;
                }
                p.loading = false;
                match result {
                    Ok((a, v, m, citations, images)) => {
                        if a.summary.block > 0 || a.summary.offset > 0 {
                            p.scroll.scroll_to_top_of_item(a.summary.block + 1);
                            p.lines.seek(a.summary.block, a.summary.offset, false);
                        }
                        if !images.is_empty() {
                            p.image_cache = Some(gpui_kit::RetainAllImageCache::new(cx));
                        }
                        p.current = Some(Arc::new(a));
                        p.versions = v;
                        p.citations = citations;
                        p.marks = m;
                        p.images = images;
                        p.select(ranges);
                    }
                    Err(e) => {
                        p.status = e.to_string();
                        p.page = Page::Inbox;
                        s.reload_captures(cx)
                    }
                }
                cx.notify()
            });
        })
        .detach();
        cx.notify()
    }
    fn capture_back(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.capture.page == Page::Compose {
            self.leave_composer(w, cx);
            return;
        }
        if self.capture.fullscreen_image.take().is_some() {
            cx.notify();
            return;
        }
        self.capture.confirm = None;
        match self.capture.page {
            Page::Details | Page::Notes => self.capture.page = Page::Read,
            Page::Read if self.capture.immersive => self.capture.immersive = false,
            Page::Inbox => {
                self.leave_overlay(w, cx);
                return;
            }
            Page::Read if self.capture.launched_from_note => {
                self.leave_overlay(w, cx);
                return;
            }
            _ => {
                self.capture_progress();
                self.capture.page = Page::Inbox;
                self.capture.split = false;
                self.reload_captures(cx)
            }
        }
        w.focus(&self.shell_focus, cx);
        cx.notify()
    }
    pub(super) fn capture_key(
        &mut self,
        e: &KeyDownEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if e.prefer_character_input {
            return false;
        }
        let key = e.keystroke.key.as_str();
        if matches!(
            self.capture.page,
            Page::Collect | Page::Compose | Page::Details
        ) && self.capture.writing
        {
            return true;
        }
        let ctrl = keys::primary(e.keystroke.modifiers, cx);
        let child = self.has_child(cx);
        if child {
            return false;
        }
        let p = &mut self.capture;
        let selected = p.selected;
        let shell = self.shell_focus.is_focused(w);
        if p.fullscreen_image.is_some() && key != "escape" {
            return true;
        }
        if p.split && p.page == Page::Read && !shell && key == "tab" {
            return false;
        }
        match key {
            "w" if ctrl => self.close_window(w, cx),
            "escape" => self.capture_back(w, cx),
            "tab" if !ctrl => {
                if e.keystroke.modifiers.shift {
                    w.focus_prev(cx)
                } else {
                    w.focus_next(cx)
                }
            }
            "f" if ctrl && p.page == Page::Read && p.current.is_some() => {
                p.immersive = false;
                p.selection.clear();
                w.focus(&p.find.as_ref().unwrap().read(cx).focus_handle(cx), cx)
            }
            "enter"
                if p.page == Page::Read
                    && p.find
                        .as_ref()
                        .unwrap()
                        .read(cx)
                        .focus_handle(cx)
                        .is_focused(w) =>
            {
                self.capture_find(e.keystroke.modifiers.shift, cx);
                w.focus(&self.shell_focus, cx)
            }
            "n" if ctrl && p.page == Page::Inbox => self.collect_form(w, cx),
            "f" if ctrl && p.page == Page::Inbox => {
                w.focus(&p.query.as_ref().unwrap().read(cx).focus_handle(cx), cx)
            }
            "enter"
                if p.page == Page::Details
                    && p.source_url
                        .as_ref()
                        .unwrap()
                        .read(cx)
                        .focus_handle(cx)
                        .is_focused(w) =>
            {
                self.attach_capture_url(w, cx)
            }
            "enter" if ctrl && p.page == Page::Collect => self.save_form(w, cx),
            "enter" if ctrl && p.page == Page::Compose => self.save_composer(w, cx),
            "enter"
                if p.page == Page::Inbox
                    && (shell
                        || p.query
                            .as_ref()
                            .unwrap()
                            .read(cx)
                            .focus_handle(cx)
                            .is_focused(w)) =>
            {
                self.select_capture(selected, w, cx)
            }
            "up" | "down" if p.page == Page::Inbox && !p.rows.is_empty() => {
                p.selected = if key == "down" {
                    (p.selected + 1).min(p.rows.len() - 1)
                } else {
                    p.selected.saturating_sub(1)
                };
                p.list.scroll_to_item(p.selected)
            }
            "." if ctrl && p.page == Page::Read => {
                p.immersive = !p.immersive;
                w.focus(&self.shell_focus, cx)
            }
            "f3" if p.page == Page::Read => self.capture_find(e.keystroke.modifiers.shift, cx),
            "c" if ctrl && shell && p.page == Page::Read => self.capture_copy(cx),
            "enter" if ctrl && shell && p.page == Page::Read => self.cite_here(w, cx),
            "m" if ctrl && shell && p.page == Page::Read => self.capture_mark(w, cx),
            "pageup" | "pagedown" | "up" | "down" | "space" if shell && p.page == Page::Read => {
                p.keep_unread = false;
                let mut offset = p.scroll.offset();
                let step = if key == "up" || key == "down" {
                    px(54.)
                } else {
                    p.scroll.bounds().size.height * 0.85
                };
                offset.y = (offset.y
                    + if key == "pageup" || key == "up" {
                        step
                    } else {
                        -step
                    })
                .clamp(-p.scroll.max_offset().y, px(0.));
                p.scroll.set_offset(offset)
            }
            _ => return false,
        }
        cx.notify();
        true
    }
}

#[cfg(test)]
mod tests;
