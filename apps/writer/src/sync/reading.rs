//! Carry reading positions and uncommitted object drafts across an incoming
//! database replacement. The replacement supplies the snapshot and history.
use super::*;
use gpui_kit::App;

struct Position {
    id: SheetId,
    selection: Selection,
    scroll: f32,
}

impl Position {
    fn capture(editor: &Entity<EditorSession>, view: &Entity<EditorView>, cx: &App) -> Self {
        let editor = editor.read(cx);
        Self {
            id: editor.snapshot.id.clone(),
            selection: editor.selection,
            scroll: view.read(cx).scroll_offset(),
        }
    }

    fn restore(&self, editor: &Entity<EditorSession>, view: &Entity<EditorView>, cx: &mut App) {
        if editor.read(cx).snapshot.id != self.id {
            return;
        }
        editor.update(cx, |editor, cx| {
            // This also clamps both endpoints to graphemes and inline objects
            // in the new content, which may be shorter than the previous draft.
            editor.set_selection(self.selection);
            cx.notify();
        });
        view.update(cx, |view, cx| {
            view.restore_scroll_offset(self.scroll);
            cx.notify();
        });
    }
}

impl WriterWorkspace {
    pub(super) fn unsubmitted_transactions(&self, cx: &App) -> bool {
        std::iter::once(&self.editor_session)
            .chain(&self.secondary_session)
            .any(|s| s.read(cx).has_pending_transactions())
    }

    pub(super) fn restore_reading(&mut self, old: &Self, w: &mut Window, cx: &mut Context<Self>) {
        let primary = old.active_sheet_id.as_ref().and_then(|id| {
            self.repo.sheet_summary(id).ok()?;
            Some(Position::capture(&old.editor_session, &old.editor_view, cx))
        });
        let secondary = old
            .secondary_session
            .as_ref()
            .zip(old.secondary_view.as_ref())
            .map(|(editor, view)| Position::capture(editor, view, cx))
            .filter(|pos| self.repo.sheet_summary(&pos.id).is_ok());

        // Prefer the surviving pane over an unrelated first note in the group.
        // Both targets can be absent after a deletion or first-time enrollment.
        if let Some(pos) = primary.as_ref().or(secondary.as_ref()) {
            if self.active_sheet_id.as_ref() != Some(&pos.id) {
                self.open_sheet(pos.id.clone(), cx);
            }
            pos.restore(&self.editor_session, &self.editor_view, cx);
        } else if let Some(id) = &self.active_sheet_id
            && old.active_sheet_id.as_ref() != Some(id)
        {
            // The persisted caret can belong to a now-deleted note.
            let selection = self
                .navigation
                .anchors
                .get(id)
                .copied()
                .unwrap_or_else(|| Selection::caret(ByteOffset::ZERO));
            self.editor_session
                .update(cx, |e, _| e.set_selection(selection));
        }

        if primary.is_some()
            && let Some(pos) = secondary
            && let Ok(snapshot) = self.store.load_sheet(&pos.id)
        {
            self.spawn_secondary_pane(snapshot, None, cx);
            self.active_editor_pane = old.active_editor_pane;
            self.split_ratio = old.split_ratio;
            if let (Some(editor), Some(view)) = (&self.secondary_session, &self.secondary_view) {
                pos.restore(editor, view, cx);
            }
        }
        // Normal receives wait for explicit draft resolution. If a replacement
        // has already happened, keep every draft visible even if a pane or
        // its underlying note disappeared. Never apply it to the new snapshot.
        for (from, to) in std::iter::once((&old.editor_session, &self.editor_session)).chain(
            old.secondary_session.as_ref().map(|old_peer| {
                (
                    old_peer,
                    self.secondary_session
                        .as_ref()
                        .unwrap_or(&self.editor_session),
                )
            }),
        ) {
            if from.read(cx).has_pending_input() {
                from.update(cx, |previous, cx| {
                    to.update(cx, |editor, cx| {
                        editor.take_interrupted_from(previous);
                        cx.notify();
                    });
                });
            }
        }
        if old.hidden_restore_stack.is_some() {
            self.toggle_hide_interface(w, cx);
        }
        self.focus_editor(w, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::interaction::setup;
    use gpui_kit::{EntityInputHandler, TestAppContext};
    use writer_ui::editor_session::SlashCommandKind;

    #[gpui_kit::test]
    fn split_same_note_keeps_independent_selection_and_scroll_without_history(
        cx: &mut TestAppContext,
    ) {
        let (ws, v, _root) = setup(cx);
        v.update(|w, cx| {
            ws.update(cx, |s, cx| {
                s.toggle_split_editor(cx);
                s.active_editor_pane = EditorPaneSide::Secondary;
                s.split_ratio = 0.37;
                let left = Selection::range(ByteOffset(1), ByteOffset(4));
                let right = Selection::range(ByteOffset(5), ByteOffset(2));
                s.editor_session.update(cx, |ed, _| ed.set_selection(left));
                s.secondary_session
                    .as_ref()
                    .unwrap()
                    .update(cx, |ed, _| ed.set_selection(right));
                s.editor_view
                    .update(cx, |view, _| view.restore_scroll_offset(128.));
                s.secondary_view
                    .as_ref()
                    .unwrap()
                    .update(cx, |view, _| view.restore_scroll_offset(91.));
                s.reload_replaced_vault(true, w, cx);
                assert_eq!(s.split_ratio, 0.37);
                assert_eq!(s.active_editor_pane, EditorPaneSide::Secondary);
                let peer = s.secondary_session.as_ref().unwrap().read(cx);
                assert_eq!(s.editor_session.read(cx).selection, left);
                assert_eq!(peer.selection, right);
                assert_eq!(s.editor_view.read(cx).scroll_offset(), 128.);
                assert_eq!(
                    s.secondary_view.as_ref().unwrap().read(cx).scroll_offset(),
                    91.
                );
                assert_eq!(peer.history.undo_len(), 0);
                assert!(peer.focus_handle.is_focused(w));
            })
        });
    }

    #[gpui_kit::test]
    fn shorter_incoming_chinese_text_clamps_old_selection_to_whole_characters(
        cx: &mut TestAppContext,
    ) {
        let (ws, v, _root) = setup(cx);
        v.update(|w, cx| {
            ws.update(cx, |s, cx| {
                let old = s.editor_session.read(cx).snapshot.clone();
                let original = Selection::range(ByteOffset(1), ByteOffset(5));
                s.editor_session
                    .update(cx, |ed, _| ed.set_selection(original));
                let tx = EditTransaction::simple_text(
                    &old,
                    writer_core::TextEdit::replace(ByteOffset(0), ByteOffset(5), "界"),
                    original,
                    Selection::caret(ByteOffset(3)),
                    false,
                    "incoming",
                );
                s.store.commit_transaction(old.id, tx, now_secs()).unwrap();
                s.reload_replaced_vault(true, w, cx);
                let e = s.editor_session.read(cx);
                assert_eq!(e.snapshot.text_string(), "界");
                assert_eq!(e.selection, Selection::range(ByteOffset(0), ByteOffset(3)));
                assert_eq!(e.history.undo_len(), 0);
            })
        });
    }

    #[gpui_kit::test]
    fn moved_note_stays_open_and_deleted_pane_falls_back_to_surviving_note(
        cx: &mut TestAppContext,
    ) {
        let (ws, v, _root) = setup(cx);
        v.update(|w, cx| {
            ws.update(cx, |s, cx| {
                let a = SheetId("alpha".into());
                let b = SheetId("beta".into());
                let group = GroupId("elsewhere".into());
                s.open_sheet_in_secondary(b.clone(), cx);
                s.secondary_session.as_ref().unwrap().update(cx, |ed, _| {
                    ed.set_selection(Selection::caret(ByteOffset(3)))
                });
                s.repo.create_group(group.clone(), "新组", None).unwrap();
                s.repo
                    .transfer_sheet_between_groups(&a, &group, now_secs())
                    .unwrap();
                s.reload_replaced_vault(true, w, cx);
                assert_eq!(s.active_group_id, group);
                assert_eq!(s.active_sheet_id.as_ref(), Some(&a));
                assert_eq!(s.secondary_id.as_ref(), Some(&b));
                s.repo.trash_sheet(&a, now_secs()).unwrap();
                s.reload_replaced_vault(true, w, cx);
                assert_eq!(s.active_sheet_id.as_ref(), Some(&b));
                assert!(s.secondary_session.is_none());
                assert_eq!(s.editor_session.read(cx).selection.head, ByteOffset(3));
                s.repo.trash_sheet(&b, now_secs()).unwrap();
                s.reload_replaced_vault(true, w, cx);
                assert_ne!(s.active_sheet_id.as_ref(), Some(&b));
                assert_ne!(s.active_sheet_id.as_ref(), Some(&a));
                assert!(s.secondary_id.is_none());
            })
        });
    }

    #[gpui_kit::test]
    fn protect_both_panes_during_composition_child_edits_and_unsubmitted_writes(
        cx: &mut TestAppContext,
    ) {
        let (ws, v, _root) = setup(cx);
        v.update(|w, cx| {
            ws.update(cx, |s, cx| {
                s.open_sheet_in_secondary(SheetId("beta".into()), cx);
                s.sync.last_edit = Instant::now() - Duration::from_secs(3);
                assert!(s.sync_idle(cx));
                s.backup_busy = true;
                assert!(!s.sync_idle(cx));
                s.backup_busy = false;
                for editor in [
                    s.editor_session.clone(),
                    s.secondary_session.clone().unwrap(),
                ] {
                    editor.update(cx, |ed, c| {
                        ed.replace_and_mark_text_in_range(None, "拼", None, w, c)
                    });
                    assert!(!s.sync_idle(cx));
                    editor.update(cx, |ed, _| ed.cancel_ime_composition());
                    assert!(s.sync_idle(cx));
                    for kind in [
                        SlashCommandKind::Table,
                        SlashCommandKind::Annotation,
                        SlashCommandKind::Footnote,
                    ] {
                        editor.update(cx, |ed, c| {
                            ed.insert_newline();
                            ed.replace_text_in_range(None, "/", w, c);
                            assert!(ed.apply_slash_command(kind));
                        });
                        assert!(s.has_child(cx));
                        assert!(!s.sync_idle(cx));
                        editor.update(cx, |ed, _| {
                            if ed.active_table.is_some() {
                                ed.close_table(false);
                            } else {
                                ed.close_footnote(false);
                            }
                        });
                        assert!(s.unsubmitted_transactions(cx));
                        assert!(!s.sync_idle(cx));
                        assert!(s.saved(cx));
                        s.sync.last_edit = Instant::now() - Duration::from_secs(3);
                        assert!(s.sync_idle(cx));
                    }
                }
            })
        });
    }
    fn interrupt_note(
        s: &mut WriterWorkspace,
        text: &str,
        w: &mut Window,
        cx: &mut Context<WriterWorkspace>,
    ) {
        s.secondary_session
            .as_ref()
            .unwrap()
            .update(cx, |peer, cx| {
                let id = peer.snapshot.objects.last().unwrap().id.clone();
                assert!(peer.open_footnote(&id));
                peer.replace_text_in_range(None, text, w, cx);
                assert!(peer.child_dirty());
            });
        s.editor_session.update(cx, |left, cx| {
            assert!(left.backspace());
            cx.notify();
        });
        s.drain_edits(cx);
    }

    #[gpui_kit::test]
    fn interrupted_drafts_survive_split_close_and_forced_reload(cx: &mut TestAppContext) {
        use writer_core::ObjectKind;
        let (ws, v, _root) = setup(cx);
        v.update(|w, cx| {
            ws.update(cx, |s, cx| {
                s.editor_session.update(cx, |left, cx| {
                    for _ in 0..2 {
                        assert!(left.insert_footnote());
                        left.close_footnote(true);
                    }
                    cx.notify();
                });
                s.toggle_split_editor(cx);
                interrupt_note(s, "第一份", w, cx);
                interrupt_note(s, "第二份", w, cx);
                assert!(!s.saved(cx));
                assert!(s.has_child(cx));
                s.sync.last_edit = Instant::now() - Duration::from_secs(3);
                assert!(!s.sync_idle(cx));
                s.toggle_split_editor(cx);
                assert!(s.secondary_session.is_some());
                s.close_window(w, cx);
                assert!(!s.waiting_for_save);
                s.reload_replaced_vault(true, w, cx);
                let peer = s.secondary_session.as_ref().unwrap();
                assert!(matches!(&peer.read(cx).interrupted_draft,
                    Some(ObjectKind::Footnote {body}) if body.source == "第一份"));
                peer.update(cx, |ed, c| {
                    assert!(ed.snapshot.objects.is_empty());
                    ed.set_selection(Selection::range(ByteOffset(1), ByteOffset(4)));
                    c.notify();
                });
            })
        });
        v.run_until_parked();
        let button = v.debug_bounds("restore-draft").unwrap();
        v.simulate_click(button.center(), Default::default());
        v.run_until_parked();
        v.update(|w, cx| {
            assert_eq!(ws.read(cx).active_editor_pane, EditorPaneSide::Secondary);
            let ed = ws.read(cx).secondary_session.as_ref().unwrap().read(cx);
            assert!(ed.focus_handle.is_focused(w));
            assert!(matches!(&ed.snapshot.objects[0].kind,
                ObjectKind::Footnote {body} if body.source == "第一份"));
            assert!(matches!(&ed.interrupted_draft,
                Some(ObjectKind::Footnote {body}) if body.source == "第二份"));
        });
        v.simulate_keystrokes("ctrl-z");
        v.run_until_parked();
        v.update(|_, cx| {
            ws.update(cx, |s, cx| {
                let peer = s.secondary_session.as_ref().unwrap();
                peer.update(cx, |ed, c| {
                    assert_eq!(ed.snapshot.text_string(), "alpha");
                    assert!(ed.snapshot.objects.is_empty());
                    assert_eq!(ed.selection, Selection::range(ByteOffset(1), ByteOffset(4)));
                    assert!(ed.redo());
                    assert!(ed.restore_interrupted());
                    assert!(ed.interrupted_draft.is_none());
                    c.notify();
                });
                assert!(s.saved(cx));
                assert!(!s.has_child(cx));
                s.toggle_split_editor(cx);
                assert!(s.secondary_session.is_none());
                let note = s
                    .store
                    .load_sheet(s.active_sheet_id.as_ref().unwrap())
                    .unwrap();
                assert_eq!(note.text_string(), "alph(fn)(fn)a");
                assert!(matches!(&note.objects[1].kind,
                    ObjectKind::Footnote {body} if body.source == "第二份"));
            })
        });
    }

    #[gpui_kit::test]
    fn orphaned_draft_can_be_copied_without_writing_another_note(cx: &mut TestAppContext) {
        let (ws, v, _root) = setup(cx);
        v.update(|w, cx| {
            ws.update(cx, |s, cx| {
                s.editor_session.update(cx, |left, _| {
                    assert!(left.insert_footnote());
                    left.close_footnote(true);
                });
                s.toggle_split_editor(cx);
                interrupt_note(s, "留下的文字", w, cx);
                assert!(!s.saved(cx));
                s.repo
                    .trash_sheet(&SheetId("alpha".into()), now_secs())
                    .unwrap();
                s.reload_replaced_vault(true, w, cx);
                assert!(s.secondary_session.is_none());
                s.editor_session.update(cx, |ed, _| {
                    assert!(!ed.restore_interrupted());
                    assert!(ed.snapshot.objects.is_empty());
                    assert!(ed.interrupted_draft.is_some());
                });
                for id in ["beta", "gamma"] {
                    s.repo.trash_sheet(&SheetId(id.into()), now_secs()).unwrap();
                }
                s.reload_replaced_vault(true, w, cx);
                assert!(s.active_sheet_id.is_none());
                assert!(s.editor_session.read(cx).read_only);
                cx.notify();
            });
        });
        v.run_until_parked();
        assert!(v.debug_bounds("restore-draft").is_none());
        let copy = v.debug_bounds("copy-draft").unwrap();
        v.simulate_click(copy.center(), Default::default());
        v.run_until_parked();
        v.update(|_, cx| {
            assert_eq!(
                cx.read_from_clipboard().unwrap().text().as_deref(),
                Some("留下的文字")
            );
            assert!(
                ws.read(cx)
                    .editor_session
                    .read(cx)
                    .interrupted_draft
                    .is_some()
            );
        });
        let discard = v.debug_bounds("discard-draft").unwrap();
        v.simulate_click(discard.center(), Default::default());
        v.run_until_parked();
        v.update(|_, cx| ws.update(cx, |s, cx| assert!(s.saved(cx))));
        assert!(v.debug_bounds("copy-draft").is_none());
    }

    #[gpui_kit::test]
    fn forced_replacement_detaches_a_dirty_child_without_editing_the_new_note(
        cx: &mut TestAppContext,
    ) {
        let (ws, v, _root) = setup(cx);
        v.update(|w, cx| {
            ws.update(cx, |s, cx| {
                s.editor_session.update(cx, |ed, cx| {
                    assert!(ed.insert_footnote());
                    ed.replace_text_in_range(None, "未提交正文", w, cx);
                });
                s.reload_replaced_vault(true, w, cx);
                let current = s.editor_session.read(cx);
                assert!(current.snapshot.objects.is_empty());
                assert_eq!(current.snapshot.text_string(), "alpha");
                assert!(matches!(&current.interrupted_draft,
                Some(writer_core::ObjectKind::Footnote { body }) if body.source == "未提交正文"));
                assert!(s.has_child(cx));
            })
        });
    }
}
