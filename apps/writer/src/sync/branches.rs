//! A branch operation is read-only for both the repository and the vault.
//! Retain the original review and per-note choices during a download.
use super::*;
use gpui_kit::Div;
use protocol::branches::Sample;
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Default)]
pub(super) struct Inspector {
    samples: BTreeMap<usize, Sample>,
    status: Option<(usize, String, bool)>,
}

impl WriterWorkspace {
    pub(super) fn inspect_branch(
        &mut self,
        index: usize,
        output: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let Some(review) = self.sync.review.clone() else {
            return;
        };
        if self.sync.busy() || self.sync.pending.is_some() || review.heads.get(index).is_none() {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.sync.task = Some(Running {
            target: self.sync.settings.clone(),
            cancel: cancel.clone(),
            applying: false,
            auto: false,
            closing: false,
            sync_job: false,
        });
        self.sync.message = self.ui.text("Verifying branch…", "正在校验分支…").into();
        let store = self.store.clone();
        let settings = self.sync.settings.clone();
        let vault = self.data_root.clone();
        let generation = self.generation;
        let exporting = output.is_some();
        let task = cx.background_spawn(async move {
            if Settings::load(&Settings::path(&vault)?)? != settings {
                return Err("Sync settings changed · 同步设置已改变".into());
            }
            protocol::branches::inspect(
                &store,
                &settings,
                &review,
                index,
                output.as_deref(),
                cancel,
            )
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                if generation != s.generation {
                    return;
                }
                s.sync.task = None;
                s.sync.message.clear();
                let (message, failed) = match result {
                    Ok(sample) => {
                        s.sync.branches.samples.insert(index, sample);
                        let label = if exporting {
                            s.ui.text("Standalone bundle saved", "已保存独立恢复包")
                        } else {
                            s.ui.text("Branch verified", "分支校验通过")
                        };
                        (label.to_owned(), false)
                    }
                    Err(error) => (error, true),
                };
                s.sync.branches.status = Some((index, message, failed));
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn export_branch(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(review) = self.sync.review.clone() else {
            return;
        };
        let Some(tip) = review.heads.get(index) else {
            return;
        };
        let generation = self.generation;
        let suggested = format!("Sanxiu-{}.bundle", &tip.id()[..12]);
        let picked = cx.prompt_for_new_path(
            self.data_root.parent().unwrap_or(&self.data_root),
            Some(&suggested),
        );
        cx.spawn(async move |this, cx| {
            let path = picked.await;
            let _ = this.update(cx, |s, cx| {
                if generation != s.generation
                    || s.sync.review.as_ref() != Some(&review)
                    || !s.on_sync_tab()
                {
                    return;
                }
                match path {
                    Ok(Ok(Some(mut path))) => {
                        if path.extension().is_none() {
                            path.set_extension("bundle");
                        }
                        if path.extension().is_none_or(|ext| ext != "bundle")
                            || path
                                .file_name()
                                .is_some_and(|n| n.as_encoded_bytes().starts_with(b"01-"))
                        {
                            s.sync.branches.status = Some((
                                index,
                                s.ui.text(
                                    "Choose a .bundle name outside the reserved 01- prefix",
                                    "请使用 .bundle 后缀，并避开仓库保留的 01- 前缀",
                                )
                                .into(),
                                true,
                            ));
                        } else {
                            s.inspect_branch(index, Some(path), cx);
                        }
                    }
                    Ok(Ok(None)) => return,
                    _ => {
                        s.sync.branches.status = Some((
                            index,
                            s.ui.text("Could not open the file chooser", "无法打开文件选择器")
                                .into(),
                            true,
                        ))
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn branch_row(
        &self,
        review: &Review,
        index: usize,
        choose: bool,
        cx: &Context<Self>,
    ) -> Div {
        let tr = |en, zh| self.ui.text(en, zh);
        let t = self.theme();
        let tip = &review.heads[index];
        let parents = tip.parent_labels();
        let origin = if parents.is_empty() {
            tr("Root version", "起始版本").to_owned()
        } else {
            format!("{} {}", tr("From", "来自父版本"), parents.join(" + "))
        };
        let mut row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .child(self.sync_button(
                format!("sync-inspect-{index}"),
                tr("Preview titles", "预览标题"),
                Action::InspectBranch(index),
                false,
                cx,
            ))
            .child(self.sync_button(
                format!("sync-export-{index}"),
                tr("Export bundle", "导出独立包"),
                Action::ExportBranch(index),
                false,
                cx,
            ));
        if choose {
            row = row.child(self.sync_button(
                format!("sync-remote-{index}"),
                tr("Use this version", "使用此版本"),
                Action::Remote(index),
                false,
                cx,
            ));
        }
        let mut card = div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap(px(5.))
            .pt(px(8.))
            .border_t_1()
            .border_color(t.hairline)
            .child(format!(
                "{} {} · {}   ·   {}   ·   {} {}   ·   {} {}",
                tr("Branch", "分支"),
                index + 1,
                &tip.id()[..8],
                history::timestamp(tip.when),
                tr("Digest", "摘要"),
                &tip.digest[..12],
                tr("Notes", "笔记"),
                tip.sheets
            ))
            .child(div().text_color(t.fg_muted).child(format!(
                "{origin}  ·  {}{}",
                tip.source.as_ref().map_or_else(
                    || tr("Device unknown", "来源设备未知").to_owned(),
                    |source| format!("{} {source}", tr("Device label", "设备标识")),
                ),
                if tip.digest == review.local {
                    tr("  ·  Matches local", "  ·  与本机一致")
                } else {
                    ""
                }
            )))
            .child(row);
        if let Some(sample) = self.sync.branches.samples.get(&index) {
            let titles = if sample.titles.is_empty() {
                tr("No live notes", "没有未删除的笔记").to_owned()
            } else {
                sample.titles.join("  /  ")
            };
            card = card.child(format!(
                "{} {}   ·   {}   {titles}",
                tr("Attachments", "附件"),
                sample.assets,
                tr("Recent titles", "近期标题")
            ));
        }
        if let Some((i, status, error)) = self.sync.branches.status.as_ref()
            && *i == index
        {
            card = card.child(
                div()
                    .text_color(if *error { t.danger } else { t.success })
                    .child(status.clone()),
            );
        }
        card
    }
}
