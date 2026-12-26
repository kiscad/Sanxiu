//! Platform-independent command identifiers and shortcut preferences. "Ctrl"
//! in the portable file means the primary shortcut key (Command on macOS).
use crate::KeybindingRegistry;

macro_rules! commands {
    ($($name:ident => ($id:literal, $en:literal, $zh:literal, $key:literal)),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
        pub enum CommandId { $($name),+ }

        impl CommandId {
            pub const ALL: &'static [Self] = &[$(Self::$name),+];
            pub fn id(self) -> &'static str {
                match self { $(Self::$name => $id),+ }
            }
            pub fn label(self, chinese: bool) -> &'static str {
                match self { $(Self::$name => if chinese { $zh } else { $en }),+ }
            }
            pub fn default_key(self, mac: bool) -> &'static str {
                // Leave system Hide, screenshots and line deletion intact.
                if mac {
                    match self {
                        Self::Replace => return "Ctrl+Alt+F",
                        Self::Trash => return "Ctrl+Alt+Backspace",
                        Self::Outline => return "Ctrl+Alt+Shift+1",
                        Self::Elements => return "Ctrl+Alt+Shift+4",
                        Self::Annotations => return "Ctrl+Alt+Shift+5",
                        Self::Theme => return "Ctrl+Alt+Shift+L",
                        _ => {}
                    }
                }
                match self { $(Self::$name => $key),+ }
            }
        }
    }
}

commands! {
    New => ("sheet.new", "New Note", "新建笔记", "Ctrl+N"),
    NewGroup => ("group.new", "New Group", "新建组", "Ctrl+Shift+N"),
    Save => ("sheet.save", "Save", "保存", "Ctrl+S"),
    SplitNote => ("sheet.split", "Split Note at Cursor", "从光标处拆分笔记", "Ctrl+Shift+B"),
    Trash => ("sheet.trash", "Move to Trash", "移入废纸篓", "Ctrl+Backspace"),
    Pin => ("sheet.pin", "Pin or Unpin in Group", "在组内置顶或取消置顶", "Ctrl+P"),
    Undo => ("edit.undo", "Undo", "撤销", "Ctrl+Z"),
    Redo => ("edit.redo", "Redo", "重做", "Ctrl+Shift+Z"),
    Bold => ("format.bold", "Bold", "粗体", "Ctrl+B"),
    Emphasis => ("format.emphasis", "Emphasis", "斜体", "Ctrl+I"),
    Link => ("format.link", "Insert Link", "插入链接", "Ctrl+K"),
    Palette => ("app.command_palette", "Command Palette", "命令面板", "Ctrl+Shift+P"),
    Quick => ("search.quick_open", "Quick Open", "快速打开", "Ctrl+O"),
    Find => ("search.find", "Find", "查找", "Ctrl+F"),
    Replace => ("search.replace", "Find & Replace", "查找与替换", "Ctrl+H"),
    Next => ("search.next", "Find Next", "查找下一处", "Ctrl+G"),
    Previous => ("search.previous", "Find Previous", "查找上一处", "Ctrl+Shift+G"),
    Filter => ("search.filter", "Filter Group", "筛选组内笔记", "Ctrl+L"),
    Library => ("pane.library", "Library", "文库", "Ctrl+1"),
    List => ("pane.sheet_list", "Notes", "笔记列表", "Ctrl+2"),
    Editor => ("pane.editor", "Focus Editor", "聚焦编辑器", "Ctrl+3"),
    Dashboard => ("pane.dashboard", "Note Sidebar", "笔记侧栏", "Ctrl+4"),
    Outline => ("sidebar.outline", "Show Outline", "显示大纲", "Ctrl+Shift+3"),
    Elements => ("sidebar.elements", "Show Elements", "显示文内元素", "Ctrl+Shift+4"),
    Annotations => ("sidebar.annotations", "Show Annotations", "显示批注", "Ctrl+Shift+5"),
    Split => ("view.split_editor", "Split View", "分屏", "Ctrl+Alt+3"),
    Hide => ("view.hide_interface", "Immersive Mode", "沉浸模式", "Ctrl+."),
    Theme => ("view.toggle_theme", "Toggle Theme", "切换主题", "Ctrl+Alt+L"),
    Back => ("navigate.back", "Back", "后退", "Ctrl+["),
    Forward => ("navigate.forward", "Forward", "前进", "Ctrl+]"),
    Export => ("export.preview", "Export Preview", "导出预览", "Ctrl+6"),
    MarkdownFolder => ("vault.markdown", "Markdown Folder Migration", "全库 Markdown 迁移", ""),
    Recent => ("vault.recent", "Recently Opened", "最近打开", ""),
    InsertNoteLink => ("sheet.insert-link", "Insert Note Link", "插入笔记链接", ""),
    NoteRelations => ("sheet.backlinks", "Links and Backlinks", "链接与反向链接", ""),
    FileLinks => ("sheet.links", "Check File Links", "检查文件链接", ""),
    AssetCenter => ("vault.attachments", "Attachment Manager", "附件管理中心", ""),
    Backups => ("vault.backups", "Library Backups", "文库备份", "Ctrl+Alt+B"),
    Sync => ("vault.sync", "Vault Sync", "文库同步", "Ctrl+Shift+S"),
    Prefs => ("app.preferences", "Preferences", "偏好设置", "Ctrl+,"),
    Shortcuts => ("app.shortcuts", "Keyboard Shortcuts", "快捷键", "Ctrl+/"),
    Close => ("window.close", "Close", "关闭", "Ctrl+W"),
}

impl CommandId {
    pub fn is_editor(self) -> bool {
        matches!(
            self,
            Self::Undo | Self::Redo | Self::Bold | Self::Emphasis | Self::Link
        )
    }
}

impl KeybindingRegistry {
    pub fn for_platform(mac: bool) -> Self {
        let bindings = CommandId::ALL
            .iter()
            .map(|cmd| (cmd.id().into(), cmd.default_key(mac).into()))
            .collect();
        Self { bindings }
    }

    pub fn command(&self, chord: &str) -> Option<CommandId> {
        if chord.is_empty() {
            return None;
        }
        CommandId::ALL.iter().copied().find(|cmd| {
            self.bindings
                .get(cmd.id())
                .is_some_and(|s| s.eq_ignore_ascii_case(chord))
        })
    }

    pub fn key(&self, cmd: CommandId) -> &str {
        self.bindings.get(cmd.id()).map_or("", String::as_str)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn platform_bindings_have_one_action_per_chord_and_ctrl_s_always_saves() {
        for mac in [false, true] {
            let keys = KeybindingRegistry::for_platform(mac);
            assert_eq!(keys.bindings.len(), CommandId::ALL.len());
            assert!(keys.detect_conflicts().is_empty());
            for &cmd in CommandId::ALL {
                if !keys.key(cmd).is_empty() {
                    assert_eq!(keys.command(keys.key(cmd)), Some(cmd));
                }
            }
            assert_eq!(keys.command("ctrl+s"), Some(CommandId::Save));
            assert_eq!(keys.command("Ctrl+6"), Some(CommandId::Export));
            assert_eq!(keys.command("Ctrl+Shift+P"), Some(CommandId::Palette));
            assert!(keys.command("Ctrl+H").is_none() == mac);
            assert!(!keys.bindings.contains_key("sheet.create_version"));
        }
    }
}
