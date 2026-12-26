//! The app owns one installation-local keymap. Standalone editors can use
//! the same default command set without requiring an application shell.
use gpui_kit::{App, Global, KeyDownEvent, Modifiers};
use std::sync::LazyLock;
use sanxiu_core::{CommandId, KeybindingRegistry};

pub struct Keymap(pub KeybindingRegistry);
impl Global for Keymap {}

pub fn current(cx: &App) -> &KeybindingRegistry {
    static MAC: LazyLock<KeybindingRegistry> =
        LazyLock::new(|| KeybindingRegistry::for_platform(true));
    static OTHER: LazyLock<KeybindingRegistry> =
        LazyLock::new(|| KeybindingRegistry::for_platform(false));
    if let Some(keys) = cx.try_global::<Keymap>() {
        &keys.0
    } else if cx.platform_info().is_mac() {
        &MAC
    } else {
        &OTHER
    }
}

pub fn primary(mods: Modifiers, cx: &App) -> bool {
    mods.secondary(cx) && !(mods.platform && mods.control) && !mods.function
}

pub fn chord(event: &KeyDownEvent, cx: &App) -> Option<String> {
    let stroke = &event.keystroke;
    let mods = stroke.modifiers;
    if event.prefer_character_input || !primary(mods, cx) {
        return None;
    }
    let key = stroke.key.as_str();
    // Some backends report shifted punctuation while others use base keys.
    let key = if mods.shift {
        match key {
            "!" => "1",
            "@" => "2",
            "#" => "3",
            "$" => "4",
            "%" => "5",
            "^" => "6",
            "&" => "7",
            "*" => "8",
            "(" => "9",
            ")" => "0",
            "?" => "/",
            "<" => ",",
            ">" => ".",
            "{" => "[",
            "}" => "]",
            _ => key,
        }
    } else {
        key
    };
    let key = match key {
        "backspace" => "Backspace".to_owned(),
        _ if key.len() == 1 && key.is_ascii() => key.to_ascii_uppercase(),
        _ => return None,
    };
    Some(format!(
        "Ctrl+{}{}{key}",
        if mods.alt { "Alt+" } else { "" },
        if mods.shift { "Shift+" } else { "" }
    ))
}

pub fn command(event: &KeyDownEvent, cx: &App) -> Option<CommandId> {
    current(cx).command(&chord(event, cx)?)
}

pub fn display(chord: &str, mac: bool) -> String {
    if mac {
        chord
            .replace("Ctrl+Alt+Shift+", "⌥⇧⌘")
            .replace("Ctrl+Shift+", "⇧⌘")
            .replace("Ctrl+Alt+", "⌥⌘")
            .replace("Ctrl+", "⌘")
            .replace("Alt+", "⌥")
            .replace("Shift+", "⇧")
            .replace("Backspace", "⌫")
    } else {
        chord.to_owned()
    }
}

pub fn label(cmd: CommandId, cx: &App) -> String {
    display(current(cx).key(cmd), cx.platform_info().is_mac())
}

pub fn apply_editor(cmd: CommandId, editor: &mut crate::editor_session::EditorSession) -> bool {
    use CommandId::*;
    if editor.child_active() || editor.ime_state.is_some() || editor.read_only {
        return false;
    }
    match cmd {
        Bold => editor.toggle_inline_wrapper("**", "**", "toggle bold"),
        Emphasis => editor.toggle_inline_wrapper("_", "_", "toggle emphasis"),
        Link => editor.insert_link(),
        Undo => editor.undo(),
        Redo => editor.redo(),
        _ => false,
    }
}

/// Keep the Mac text system's line, word and document motions separate from
/// configurable workspace shortcuts, including deletion up to a boundary.
pub(super) fn mac_text_motion(
    event: &KeyDownEvent,
    editor: &gpui_kit::Entity<crate::editor_session::EditorSession>,
    cx: &mut App,
) -> bool {
    use sanxiu_core::{ByteOffset, Selection};
    let mods = event.keystroke.modifiers;
    if mods.control || mods.platform == mods.alt || mods.function {
        return false;
    }
    let key = event.keystroke.key.as_str();
    let delete = matches!(key, "backspace" | "delete");
    let horizontal = matches!(key, "left" | "right") || delete;
    if !horizontal && !(mods.platform && matches!(key, "up" | "down")) {
        return false;
    }
    editor.update(cx, |s, cx| {
        let extend = mods.shift || delete;
        let forward = matches!(key, "right" | "down" | "delete");
        if !delete || s.selection.is_collapsed() {
            if mods.alt {
                s.move_word(forward, extend);
            } else if horizontal {
                s.move_line_boundary(forward, extend);
            } else {
                let at = ByteOffset(if forward { s.snapshot.len_bytes() } else { 0 });
                s.set_selection(if extend {
                    Selection::range(s.selection.anchor, at)
                } else {
                    Selection::caret(at)
                });
            }
        }
        if delete && !s.selection.is_collapsed() {
            s.backspace();
        }
        cx.notify();
    });
    true
}
