//! Previewing or changing a choice never starts a transfer. The final confirm
//! button submits the original review and the ID-keyed choices together.
use super::*;
use gpui_kit::Div;
use writer_store::drive::{ConflictDetails, MergeConflict, MergeReport, NoteChoice, NoteChoices};

#[derive(Clone, Copy)]
pub(super) enum Edit {
    Page(usize),
    Default(NoteChoice),
    Override(usize, Option<NoteChoice>),
    Review,
}

#[derive(Default)]
pub(super) struct Editor {
    page: usize,
    choices: NoteChoices,
}

impl Panel {
    pub(super) fn edit_conflicts(&mut self, edit: Edit) {
        let Some(report) = self.review.as_ref().and_then(|r| r.merge.as_ref()) else {
            return;
        };
        if self.pending.is_some() || report.structural_conflict || report.conflicts.is_empty() {
            return;
        }
        match edit {
            Edit::Page(i) => self.notes.page = i.min(report.conflicts.len() - 1),
            Edit::Default(choice) => self.notes.choices.default = choice,
            Edit::Override(i, value) => {
                if let Some(c) = report.conflicts.get(i) {
                    if let Some(value) = value {
                        self.notes
                            .choices
                            .overrides
                            .insert(c.sheet_id.clone(), value);
                    } else {
                        self.notes.choices.overrides.remove(&c.sheet_id);
                    }
                }
            }
            Edit::Review => self.pending = Some(Choice::ByNote(self.notes.choices.clone())),
        }
    }
}

impl WriterWorkspace {
    pub(super) fn resolution_summary(&self, report: &MergeReport, choices: &NoteChoices) -> String {
        let tr = |en, zh| self.ui.text(en, zh);
        let mut counts = [0_usize; 3];
        for c in &report.conflicts {
            counts[match choices.get(&c.sheet_id) {
                NoteChoice::KeepBoth => 0,
                NoteChoice::Local => 1,
                NoteChoice::Remote => 2,
            }] += 1;
        }
        format!(
            "{} {}   ·   {} {}   ·   {} {}",
            tr("Keep both", "保留两份"),
            counts[0],
            tr("Keep local", "保留本机"),
            counts[1],
            tr("Keep remote", "保留远端"),
            counts[2]
        )
    }

    fn property_diff(&self, a: &ConflictDetails, b: &ConflictDetails) -> String {
        let tr = |en, zh| self.ui.text(en, zh);
        let mut props = Vec::new();
        if a.group != b.group {
            props.push(format!("{} {}", tr("Group", "分组"), a.group));
        }
        if a.markup != b.markup {
            props.push(a.markup.clone());
        }
        for (label, value, other) in [
            (tr("Favorite", "收藏"), a.favorite, b.favorite),
            (tr("Material", "素材"), a.material, b.material),
            (tr("Pinned", "置顶"), a.pinned, b.pinned),
        ] {
            if value != other {
                props.push(format!("{label} {}", if value { "✓" } else { "–" }));
            }
        }
        if a.goal != b.goal {
            let value = match a.goal.as_ref() {
                None => tr("None", "无").to_owned(),
                Some((words, mode)) => format!(
                    "{} {words}",
                    match mode.as_str() {
                        "at_least" => "≥",
                        "at_most" => "≤",
                        _ => "≈",
                    }
                ),
            };
            props.push(format!("{} {value}", tr("Goal", "目标")));
        }
        if a.version_count != b.version_count {
            props.push(format!(
                "{} {}",
                tr("Versions", "历史版本"),
                a.version_count
            ));
        }
        if !a.tags.is_empty() {
            props.push(format!(
                "{} {}",
                tr("Unique tags", "独有标签"),
                a.tags.join(", ")
            ));
        }
        if !a.attachments.is_empty() {
            props.push(format!(
                "{} {}",
                tr("Unique attachments", "独有附件"),
                a.attachments.join(", ")
            ));
        }
        props.join("  ·  ")
    }

    fn conflict_preview(&self, c: &MergeConflict) -> Div {
        let tr = |en, zh| self.ui.text(en, zh);
        let mut details = div().flex().flex_col().gap(px(6.)).flex_shrink_0();
        let equal = c.local_preview.is_none() && c.remote_preview.is_none();
        if equal {
            details = details.child(tr(
                "Matching text · properties, objects or history differ",
                "正文相同，属性、内嵌对象或历史有差异",
            ));
        }
        for (label, preview, title, a, b) in [
            (
                tr("Local", "本机"),
                &c.local_preview,
                &c.local_title,
                &c.local_details,
                &c.remote_details,
            ),
            (
                tr("Remote", "远端"),
                &c.remote_preview,
                &c.remote_title,
                &c.remote_details,
                &c.local_details,
            ),
        ] {
            if !equal {
                let text = match preview.as_deref() {
                    None => tr("Deleted", "已删除"),
                    Some("") => tr("Empty note", "空白笔记"),
                    Some(text) => text,
                };
                details = details.child(format!("{label}   ·   {text}"));
            }
            if title.is_some() {
                let diff = self.property_diff(a, b);
                if !diff.is_empty() {
                    details = details.child(
                        div()
                            .text_color(self.theme().fg_muted)
                            .child(format!("{label}   ·   {diff}")),
                    );
                }
            }
        }
        details
    }

    pub(super) fn note_review(
        &self,
        mut content: Div,
        report: &MergeReport,
        remote: usize,
        cx: &Context<Self>,
    ) -> Div {
        let tr = |en, zh| self.ui.text(en, zh);
        let row = || div().flex().flex_wrap().items_center().gap(px(6.));
        let n = report.conflicts.len();
        let i = self.sync.notes.page;
        let Some(c) = report.conflicts.get(i) else {
            return content;
        };
        let title = |name: &Option<String>| {
            name.as_deref()
                .unwrap_or(tr("Deleted", "已删除"))
                .chars()
                .take(26)
                .collect::<String>()
        };
        let heading = div().text_color(self.theme().fg_muted).child(format!(
            "{}  ↔  {}",
            title(&c.local_title),
            title(&c.remote_title)
        ));
        let later = self.sync_button(
            "sync-back",
            tr("Later", "稍后处理"),
            Action::Back,
            false,
            cx,
        );
        if n == 1 {
            return content
                .child(heading)
                .child(tr(
                    "Independent edits will be merged.",
                    "独立修改将自动合并。",
                ))
                .child(
                    row()
                        .child(self.sync_button(
                            "sync-both",
                            tr("Keep both", "两份都保留"),
                            Action::KeepBoth,
                            true,
                            cx,
                        ))
                        .child(self.sync_button(
                            "sync-local",
                            tr("Prefer local", "以本机为准"),
                            Action::Local,
                            false,
                            cx,
                        ))
                        .child(self.sync_button(
                            "sync-remote-0",
                            tr("Prefer remote", "以远端为准"),
                            Action::Remote(remote),
                            false,
                            cx,
                        ))
                        .child(later),
                )
                .child(self.conflict_preview(c));
        }

        let choices = &self.sync.notes.choices;
        let current = choices.overrides.get(&c.sheet_id);
        let mut defaults = row().child(tr("Default", "默认"));
        let mut per_note = row().child(tr("This note", "本篇")).child(self.sync_button(
            "sync-follow",
            tr("Use default", "跟随默认"),
            Action::Notes(Edit::Override(i, None)),
            current.is_none(),
            cx,
        ));
        for (key, label, value) in [
            ("both", tr("Keep both", "保留两份"), NoteChoice::KeepBoth),
            ("local", tr("Local", "本机"), NoteChoice::Local),
            ("remote", tr("Remote", "远端"), NoteChoice::Remote),
        ] {
            defaults = defaults.child(self.sync_button(
                format!("sync-all-{key}"),
                label,
                Action::Notes(Edit::Default(value)),
                choices.default == value,
                cx,
            ));
            per_note = per_note.child(self.sync_button(
                format!("sync-note-{key}"),
                label,
                Action::Notes(Edit::Override(i, Some(value))),
                current == Some(&value),
                cx,
            ));
        }
        let mut navigation = row().child(format!("{} / {n}", i + 1));
        if i > 0 {
            navigation = navigation.child(self.sync_button(
                "sync-prev",
                tr("Previous", "上一篇"),
                Action::Notes(Edit::Page(i - 1)),
                false,
                cx,
            ));
        }
        if i + 1 < n {
            navigation = navigation.child(self.sync_button(
                "sync-next",
                tr("Next", "下一篇"),
                Action::Notes(Edit::Page(i + 1)),
                false,
                cx,
            ));
        }
        content = content
            .child(defaults)
            .child(navigation.child(heading))
            .child(per_note)
            .child(
                row()
                    .child(self.sync_button(
                        "sync-review-choices",
                        tr("Review choices", "核对选择"),
                        Action::Notes(Edit::Review),
                        true,
                        cx,
                    ))
                    .child(later)
                    .child(format!(
                        "{} {}",
                        tr("Overrides", "单独指定"),
                        choices.overrides.len()
                    )),
            );
        content.child(self.conflict_preview(c))
    }
}
