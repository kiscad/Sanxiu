//! Dashboard actions carry the sheet and revision that were visible when
//! their control was rendered. Metadata writes are scoped to that sheet.
use super::*;
use writer_core::{ProofreadSuggestion, StandardPageConfig, compute_sheet_statistics};
use writer_ui::dashboard::DashboardIndex;

pub(super) struct Dashboard {
    input: Entity<InputState>,
    index: Option<DashboardIndex>,
    editing: Option<(SheetId, Option<String>)>,
    renamed: Option<(SheetId, String, String)>,
    keywords: Option<(SheetId, Vec<String>)>,
    group_stats: Option<Aggregate>,
    pending: Option<Vec<ProofreadSuggestion>>,
    keyword_request: u64,
    feedback: String,
}
struct Aggregate {
    target: SheetId,
    count: usize,
    selected: Option<Vec<SheetId>>,
    group: GroupId,
    revision: writer_core::Revision,
    words: Option<Result<usize, String>>,
    request: uuid::Uuid,
}

impl Dashboard {
    pub(super) fn new(w: &mut Window, cx: &mut Context<WriterWorkspace>) -> Self {
        Self {
            index: None,
            input: cx.new(|cx| InputState::new(w, cx)),
            editing: None,
            renamed: None,
            keywords: None,
            group_stats: None,
            pending: None,
            keyword_request: 0,
            feedback: String::new(),
        }
    }
    fn update_keywords(&mut self, id: &SheetId, repo: &LibraryRepository, failed: &str) {
        self.keyword_request += 1;
        match repo.keywords_for_sheet(id) {
            Ok(words) => self.keywords = Some((id.clone(), words)),
            Err(e) => {
                self.feedback = format!("{failed} · {e}");
                self.keywords = Some((id.clone(), vec![]));
            }
        }
    }
}

impl WriterWorkspace {
    fn project_for_group(&self, group: &GroupId) -> Option<&GroupId> {
        let mut current = group;
        for _ in 0..=self.groups.len() {
            if let Some(p) = self.project_layouts.get(current) {
                return Some(&p.project_id);
            }
            current = self
                .groups
                .iter()
                .find(|g| &g.id == current)?
                .parent_id
                .as_ref()?;
        }
        None
    }

    fn edit_keyword(
        &mut self,
        word: &str,
        rename: Option<&str>,
        add: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let word = word.trim();
        let Some(id) = self.command_target() else {
            return false;
        };
        let session = self.target_editor_session(self.active_editor_pane);
        let snap = &session.read(cx).snapshot;
        if snap.id != id || word.is_empty() {
            return false;
        }
        let scope = self
            .project_for_group(&snap.group_id)
            .map_or("notes", |p| p.0.as_str());
        let result = if let Some(from) = rename {
            self.repo.rename_sheet_keyword(scope, &id, from, word)
        } else if add {
            self.repo
                .add_keyword_to_sheet(scope, &id, word, "#3b82f6")
                .map(|_| ())
        } else {
            self.repo.remove_keyword_from_sheet(&id, word)
        };
        if let Err(e) = result {
            self.dashboard.feedback = format!(
                "{} · {e}",
                self.ui.text("Cannot update keywords", "未能修改关键词")
            );
            cx.notify();
            return false;
        }
        if let Some(from) = rename {
            self.dashboard.renamed = Some((id.clone(), word.to_owned(), from.to_owned()));
            self.keyword_undo = None;
        } else {
            self.keyword_undo = Some((id.clone(), word.to_owned(), !add));
            self.dashboard.renamed = None;
        }
        self.dashboard.feedback.clear();
        self.dashboard.update_keywords(
            &id,
            &self.repo,
            self.ui.text("Cannot read keywords", "未能读取关键词"),
        );
        self.invalidate_quick_open();
        self.list.invalidate();
        cx.notify();
        true
    }

    pub(super) fn dashboard_input_key(
        &mut self,
        key: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.overlay != OverlayMode::None
            || !self.dashboard.input.read(cx).focus_handle(cx).is_focused(w)
        {
            return false;
        }
        if key == "enter" {
            self.commit_keyword(w, cx);
        } else if key == "escape" || key == "tab" {
            self.dashboard.editing = None;
            self.focus_editor(w, cx);
            cx.notify();
        }
        true
    }

    fn commit_keyword(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some((id, from)) = self.dashboard.editing.clone() else {
            return;
        };
        if self.command_target().as_ref() != Some(&id) {
            return;
        }
        let new = self.dashboard.input.read(cx).value().trim().to_string();
        if new.is_empty() {
            self.dashboard.feedback = self.ui.text("Enter a keyword", "请输入关键词").into();
            cx.notify();
            return;
        }
        if self.dashboard.keywords.as_ref().is_some_and(|(_, words)| {
            words
                .iter()
                .any(|old| old.to_lowercase() == new.to_lowercase())
        }) {
            self.dashboard.feedback = self
                .ui
                .text("Keyword already present", "此稿件已有该关键词")
                .into();
            cx.notify();
            return;
        }
        if self.edit_keyword(&new, from.as_deref(), true, cx) {
            self.dashboard.editing = None;
            self.focus_editor(w, cx);
        }
    }

    fn change_goal(&mut self, id: SheetId, goal: Option<(usize, GoalDirection)>) {
        let result = match goal {
            Some((n, dir)) => self.repo.set_sheet_goal(&id, n, dir),
            None => self.repo.clear_sheet_goal(&id),
        };
        match result {
            Ok(()) => {
                if let Some(goal) = goal {
                    self.goals.insert(id, goal);
                } else {
                    self.goals.remove(&id);
                }
                self.dashboard.feedback.clear();
            }
            Err(e) => {
                self.dashboard.feedback = format!(
                    "{} · {e}",
                    self.ui
                        .text("Cannot update writing goal", "未能修改写作目标")
                )
            }
        }
    }

    pub(super) fn handle_dashboard_action(
        &mut self,
        action: DashboardAction,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.command_target() else {
            return;
        };
        let entity = self.target_editor_session(self.active_editor_pane);
        if entity.read(cx).snapshot.id != id {
            return;
        }
        let (n, dir) = self
            .goals
            .get(&id)
            .copied()
            .unwrap_or((self.goal_words, self.goal_direction));
        match action {
            DashboardAction::SelectTab(t) => {
                self.dashboard_tab = t;
                self.dashboard.editing = None;
            }
            DashboardAction::ToggleFavorite => {
                self.change_flags(&id, Some(!entity.read(cx).snapshot.favorite), None, cx)
            }
            DashboardAction::ToggleMaterial => {
                self.dashboard.group_stats = None;
                self.change_flags(&id, None, Some(!entity.read(cx).snapshot.material), cx)
            }
            DashboardAction::AddQuickKeyword(kw) => {
                self.edit_keyword(&kw, None, true, cx);
            }
            DashboardAction::RemoveKeyword(kw) => {
                self.edit_keyword(&kw, None, false, cx);
            }
            DashboardAction::UndoKeyword => {
                if let Some((target, kw, add)) = self.keyword_undo.clone()
                    && id == target
                {
                    self.edit_keyword(&kw, None, add, cx);
                } else if let Some((target, from, to)) = self.dashboard.renamed.clone()
                    && id == target
                {
                    self.edit_keyword(&to, Some(&from), true, cx);
                }
            }
            DashboardAction::JumpToOffset(off) => entity.update(cx, |s, cx| {
                s.set_selection(Selection::caret(off));
                cx.notify();
            }),
            DashboardAction::AdjustGoalWords(delta) => self.change_goal(
                id,
                Some((n.saturating_add_signed(delta).clamp(100, 100000), dir)),
            ),
            DashboardAction::ResetGoal => self.change_goal(id, None),
            DashboardAction::CycleGoalDirection => {
                let next = match dir {
                    GoalDirection::AtLeast => GoalDirection::About,
                    GoalDirection::About => GoalDirection::AtMost,
                    GoalDirection::AtMost => GoalDirection::AtLeast,
                };
                self.change_goal(id, Some((n, next)));
            }
            DashboardAction::IgnoreSuggestion(item) => {
                if let Some(pending) = &mut self.dashboard.pending {
                    pending.retain(|p| p.id != item.id);
                }
            }
            DashboardAction::ApplySuggestion(item) => {
                if item.is_applicable(&entity.read(cx).snapshot) {
                    let message = self.ui.text("Accept suggestion", "采纳校对建议");
                    entity.update(cx, |s, cx| {
                        let old = s.selection;
                        s.set_selection(Selection::range(
                            ByteOffset(item.byte_start),
                            ByteOffset(item.byte_end),
                        ));
                        if !s.insert_text_plain(&item.replacement, message) {
                            s.set_selection(old);
                        }
                        cx.notify();
                    });
                }
            }
            DashboardAction::Aggregate => self.count_range(cx),
            _ => return,
        }
        cx.notify();
    }

    fn count_range(&mut self, cx: &mut Context<Self>) {
        if !self.saved(cx) {
            return;
        }
        let session = self.target_editor_session(self.active_editor_pane);
        let snap = &session.read(cx).snapshot;
        let group = snap.group_id.clone();
        let multi =
            self.active_editor_pane == EditorPaneSide::Primary && self.selected_sheets.len() > 1;
        let selected = multi.then(|| self.selected_sheets.clone());
        let repo = self.repo.clone();
        let generation = self.generation;
        let request = uuid::Uuid::new_v4();
        self.dashboard.group_stats = Some(Aggregate {
            target: snap.id.clone(),
            count: 0,
            selected: selected.clone(),
            group: group.clone(),
            revision: snap.rev,
            words: None,
            request,
        });
        let task = cx.background_spawn(async move {
            let ids = if let Some(selected) = selected {
                selected
            } else {
                repo.list_sheets_in_group(&group)
                    .map_err(|e| e.to_string())?
                    .into_iter()
                    .filter(|r| !r.material)
                    .map(|r| r.id)
                    .collect()
            };
            let mut count = 0;
            let mut words = 0;
            for chunk in ids.chunks(64) {
                for sheet in repo.load_for_export(chunk).map_err(|e| e.to_string())? {
                    if sheet.material {
                        continue;
                    }
                    count += 1;
                    words += compute_sheet_statistics(&sheet, StandardPageConfig::default()).words;
                }
            }
            Ok::<_, String>((count, words))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |ws, cx| {
                if ws.generation == generation
                    && let Some(stats) = &mut ws.dashboard.group_stats
                    && stats.request == request
                {
                    stats.words = Some(result.map(|(count, words)| {
                        stats.count = count;
                        words
                    }));
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

impl WriterWorkspace {
    pub(super) fn render_dashboard(&mut self, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let side = self.active_editor_pane;
        let session = self.target_editor_session(side);
        let editor = session.read(cx);
        let snapshot = &editor.snapshot;
        let id = snapshot.id.clone();
        let rev = snapshot.rev;
        if self.command_target().as_ref() != Some(&id) {
            return div().into_any_element();
        }
        if self
            .dashboard
            .keywords
            .as_ref()
            .is_none_or(|(target, _)| target != &id)
        {
            self.dashboard.feedback.clear();
            self.dashboard.editing = None;
            self.dashboard.keyword_request += 1;
            self.dashboard.group_stats = None;
            let target = id.clone();
            let request = self.dashboard.keyword_request;
            let generation = self.generation;
            self.dashboard.keywords = Some((id.clone(), vec![]));
            let repo = self.repo.clone();
            cx.spawn(async move |this, cx| {
                let query_target = target.clone();
                let result = cx
                    .background_spawn(async move { repo.keywords_for_sheet(&query_target) })
                    .await;
                let _ = this.update(cx, |ws, cx| {
                    if generation != ws.generation || ws.dashboard.keyword_request != request {
                        return;
                    }
                    match result {
                        Ok(words) => ws.dashboard.keywords = Some((target, words)),
                        Err(e) => {
                            ws.dashboard.feedback = format!(
                                "{} · {e}",
                                ws.ui.text("Cannot read keywords", "未能读取关键词")
                            )
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        let (goal_words, goal_direction) = self
            .goals
            .get(&id)
            .copied()
            .unwrap_or((self.goal_words, self.goal_direction));
        let can_undo = self
            .keyword_undo
            .as_ref()
            .is_some_and(|(target, _, _)| *target == id)
            || self
                .dashboard
                .renamed
                .as_ref()
                .is_some_and(|(target, _, _)| *target == id);
        let ws = cx.entity().downgrade();
        let generation = self.generation;
        let group = self
            .groups
            .iter()
            .find(|g| g.id == snapshot.group_id)
            .map(|g| self.project_group_name(g))
            .unwrap_or_default();
        let side_label = if self.secondary_id.is_some() {
            match side {
                EditorPaneSide::Primary => self.ui.text("Left sheet", "左稿"),
                EditorPaneSide::Secondary => self.ui.text("Right sheet", "右稿"),
            }
        } else {
            self.ui.text("Sheet", "稿件")
        };
        if self
            .dashboard
            .index
            .as_ref()
            .is_none_or(|i| i.id != id || i.revision != rev || i.chinese != self.ui.chinese)
        {
            self.dashboard.pending = None;
            self.dashboard.index = Some(DashboardIndex::new(snapshot, self.ui.chinese));
        }
        if self.dashboard_tab == DashboardTab::Suggestions && self.dashboard.pending.is_none() {
            self.dashboard.pending = Some(suggestions(snapshot, self.ui.chinese));
        }
        let index = self.dashboard.index.as_ref().unwrap();
        let title = if index.title.is_empty() {
            self.ui.text("Untitled", "无标题")
        } else {
            &index.title
        };
        let project = self
            .project_for_group(&snapshot.group_id)
            .and_then(|id| self.projects.iter().find(|p| &p.id == id));
        let holder = project.map_or_else(
            || group.to_string(),
            |proj| format!("{} / {group}", proj.name),
        );
        let mut scope = format!("{side_label} · {holder} / {title}");
        if self.secondary_id.is_some() && self.secondary_id == self.active_sheet_id {
            scope = format!("{} · {scope}", self.ui.text("Shared", "同稿"));
        }
        let multi = side == EditorPaneSide::Primary && self.selected_sheets.len() > 1;
        if multi {
            scope = format!(
                "{} {} · {scope}",
                self.selected_sheets.len(),
                self.ui.text("selected", "篇已选")
            );
        }
        let aggregate_action = if multi {
            self.ui.text("Count selected sheets", "统计已选稿件")
        } else {
            self.ui.text("Count this group", "统计当前组")
        };
        let aggregate_result = self
            .dashboard
            .group_stats
            .as_ref()
            .filter(|a| {
                a.target == id
                    && a.revision == rev
                    && a.group == snapshot.group_id
                    && a.selected.as_ref() == multi.then_some(&self.selected_sheets)
            })
            .map(|a| match &a.words {
                None => self.ui.text("Counting…", "正在统计…").into(),
                Some(Err(e)) => format!("{} · {e}", self.ui.text("Counting failed", "统计失败")),
                Some(Ok(words)) => format!(
                    "{} {} · {words} {}",
                    a.count,
                    self.ui.text("sheets", "篇"),
                    self.ui.text("words", "字词")
                ),
            });
        let keyword_input = self
            .dashboard
            .editing
            .as_ref()
            .filter(|(target, _)| *target == id)
            .map(|_| self.dashboard.input.clone());
        let keywords = self
            .dashboard
            .keywords
            .as_ref()
            .map_or(&[][..], |(_, words)| words.as_slice());
        render_dashboard_panel(
            DashboardProps {
                active_tab: self.dashboard_tab,
                index,
                snapshot,
                selection: editor.selection,
                keywords,
                suggestions: self.dashboard.pending.as_deref().unwrap_or_default(),
                goal_words,
                goal_direction,
                theme: self.theme(),
                chinese: self.ui.chinese,
                scope,
                aggregate_action,
                aggregate_result,
                keyword_input,
                can_undo,
                feedback: &self.dashboard.feedback,
                has_goal: self.goals.contains_key(&id),
            },
            move |action, w, cx| {
                let _ = ws.update(cx, |s, cx| {
                    if s.generation != generation
                        || s.overlay != OverlayMode::None
                        || s.active_editor_pane != side
                        || !s.show_dashboard
                        || s.command_target().as_ref() != Some(&id)
                        || s.has_child(cx)
                        || s.target_editor_session(side).read(cx).snapshot.rev != rev
                    {
                        return;
                    }
                    match action {
                        DashboardAction::FilterKeyword(kw) => {
                            s.list.scope = Some(SearchScope::Keywords);
                            s.show_sheet_filter = true;
                            s.show_pane(Pane::Sheets, false, w, cx);
                            s.sheet_filter_input
                                .update(cx, |input, cx| input.set_value(kw, w, cx));
                            s.list.invalidate();
                            s.refresh_query(cx);
                            let focus = s.sheet_filter_input.read(cx).focus_handle(cx);
                            w.focus(&focus, cx);
                        }
                        DashboardAction::EditKeyword(old) => {
                            s.dashboard.feedback.clear();
                            s.dashboard.editing = Some((id.clone(), old.clone()));
                            let hint = s.ui.text("Keyword", "关键词");
                            s.dashboard.input.update(cx, |input, cx| {
                                input.set_placeholder(hint, w, cx);
                                input.set_value(old.unwrap_or_default(), w, cx)
                            });
                            let focus = s.dashboard.input.read(cx).focus_handle(cx);
                            w.focus(&focus, cx);
                        }
                        DashboardAction::CommitKeyword => s.commit_keyword(w, cx),
                        DashboardAction::CancelKeyword => {
                            s.dashboard.editing = None;
                            s.dashboard.feedback.clear();
                            s.focus_editor(w, cx);
                        }
                        DashboardAction::Aggregate => {
                            s.after_save(w, cx, |s, _, cx| s.count_range(cx))
                        }
                        action => {
                            let focus = matches!(
                                action,
                                DashboardAction::JumpToOffset(_)
                                    | DashboardAction::ApplySuggestion(_)
                                    | DashboardAction::SelectTab(_)
                            );
                            s.handle_dashboard_action(action, cx);
                            if focus {
                                s.focus_editor(w, cx);
                            }
                        }
                    }
                    cx.notify();
                });
            },
        )
        .into_any_element()
    }
}

/// Small, deterministic offline rules. Never change fenced code, object
/// payloads, links, formatting marks, indentation, or Markdown hard breaks.
fn suggestions(snapshot: &SheetSnapshot, chinese: bool) -> Vec<ProofreadSuggestion> {
    use writer_core::{BlockKind, parse_xl};
    let src = snapshot.text_string();
    let mut result = Vec::new();
    for b in parse_xl(snapshot).blocks {
        if matches!(
            b.kind,
            BlockKind::CodeBlock { .. } | BlockKind::RawSourceBlock | BlockKind::LineComment
        ) {
            continue;
        }
        let raw = &src[b.source_range.clone()];
        if raw.starts_with("![") {
            continue;
        }
        for (pair, one) in [
            ("  ", " "),
            ("，，", "，"),
            ("。。", "。"),
            ("、、", "、"),
            (",,", ","),
        ] {
            for (i, _) in raw.match_indices(pair) {
                let end = i + pair.len();
                if pair == "  "
                    && (!raw[..i].ends_with(|c: char| !c.is_whitespace())
                        || !raw[end..].starts_with(|c: char| !c.is_whitespace()))
                {
                    continue;
                }
                let start = b.source_range.start + i;
                let end = start + pair.len();
                if b.spans
                    .iter()
                    .any(|s| start < s.full_range.end && end > s.full_range.start)
                    || snapshot
                        .objects
                        .iter()
                        .any(|o| start < o.end.0 && end > o.start.0)
                {
                    continue;
                }
                result.push(ProofreadSuggestion {
                    id: format!("{}-{}-{start}", snapshot.id.0, snapshot.rev.0),
                    sheet_id: snapshot.id.clone(),
                    expected_rev: snapshot.rev,
                    category: if chinese { "排版" } else { "Typography" }.into(),
                    byte_start: start,
                    byte_end: end,
                    expected_snippet: pair.into(),
                    replacement: one.into(),
                    message: match (chinese, pair == "  ") {
                        (true, true) => "重复空格",
                        (false, true) => "Repeated space",
                        (true, false) => "重复标点",
                        (false, false) => "Repeated punctuation",
                    }
                    .into(),
                });
            }
        }
    }
    result.sort_by_key(|s| s.byte_start);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::output::with_workspace;
    use gpui_kit::TestAppContext;

    #[gpui_kit::test]
    fn dashboard_goal_keyword_and_jump_are_pane_scoped(cx: &mut TestAppContext) {
        with_workspace(cx, |ws, window, cx| {
            use DashboardAction::*;
            let left = SheetId("left".into());
            let right = SheetId("right".into());
            ws.open_sheet_in_secondary(right.clone(), cx);
            ws.active_editor_pane = EditorPaneSide::Secondary;
            ws.show_dashboard = true;
            let _ = ws.render_dashboard(cx);

            ws.handle_dashboard_action(AdjustGoalWords(200), cx);
            ws.handle_dashboard_action(CycleGoalDirection, cx);
            let goals = ws.repo.load_goals().unwrap();
            assert_eq!(goals.get(&right), Some(&(700, GoalDirection::About)));
            assert!(!goals.contains_key(&left));
            ws.handle_dashboard_action(AddQuickKeyword("Draft".into()), cx);
            assert_eq!(ws.repo.keywords_for_sheet(&right).unwrap(), vec!["Draft"]);
            assert!(ws.repo.keywords_for_sheet(&left).unwrap().is_empty());

            ws.dashboard.editing = Some((right.clone(), Some("Draft".into())));
            ws.dashboard
                .input
                .update(cx, |input, cx| input.set_value("旅行", window, cx));
            ws.commit_keyword(window, cx);
            assert_eq!(ws.repo.keywords_for_sheet(&right).unwrap(), vec!["旅行"]);
            ws.handle_dashboard_action(UndoKeyword, cx);
            assert_eq!(ws.repo.keywords_for_sheet(&right).unwrap(), vec!["Draft"]);
            ws.handle_dashboard_action(RemoveKeyword("Draft".into()), cx);
            assert!(ws.repo.keywords_for_sheet(&right).unwrap().is_empty());
            ws.active_editor_pane = EditorPaneSide::Primary;
            ws.handle_dashboard_action(UndoKeyword, cx);
            assert!(ws.repo.keywords_for_sheet(&left).unwrap().is_empty());
            ws.active_editor_pane = EditorPaneSide::Secondary;
            ws.handle_dashboard_action(UndoKeyword, cx);
            assert_eq!(ws.repo.keywords_for_sheet(&right).unwrap(), vec!["Draft"]);
            let original = ws.editor_session.read(cx).selection;
            ws.handle_dashboard_action(JumpToOffset(ByteOffset(3)), cx);
            assert_eq!(
                ws.secondary_session
                    .as_ref()
                    .unwrap()
                    .read(cx)
                    .selection
                    .head,
                ByteOffset(3)
            );
            assert_eq!(ws.editor_session.read(cx).selection, original);
            ws.handle_dashboard_action(ResetGoal, cx);
            assert!(ws.repo.load_goals().unwrap().is_empty());
        });
    }

    #[test]
    fn suggestions_keep_protected_ranges_and_recheck_snippet() {
        let source = "中文，，hello  world  \n  indent\n~~a  b~~\n```\nfoo  bar\n```\n";
        let mut sheet = SheetSnapshot::new(SheetId("s".into()), GroupId("g".into()), source);
        let items = suggestions(&sheet, true);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].byte_start, "中文".len());
        assert!(items.iter().all(|item| item.is_applicable(&sheet)));
        sheet.rev.0 += 1;
        assert!(items.iter().all(|item| !item.is_applicable(&sheet)));
    }
}
