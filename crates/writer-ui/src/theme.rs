//! Sanxiu reading surfaces, ink and semantic interaction colors.
//! Neutral selections preserve context when focus moves back to the page.

use gpui_kit::{Hsla, rgb, rgba};

#[derive(Debug, Clone, Copy)]
pub struct WriterTheme {
    pub dark: bool,
    // Surfaces
    pub bg_toolbar: Hsla,
    pub bg_library: Hsla,
    pub bg_sheet_list: Hsla,
    pub bg_editor: Hsla,
    pub bg_dashboard: Hsla,
    pub bg_popover: Hsla,
    pub bg_button: Hsla,
    pub bg_button_hover: Hsla,
    pub bg_code: Hsla,
    // Borders / hairlines
    pub hairline: Hsla,
    pub border_popover: Hsla,
    // Typography
    pub fg_primary: Hsla,
    pub fg_heading: Hsla,
    pub fg_secondary: Hsla,
    pub fg_muted: Hsla,
    pub fg_marker: Hsla,
    // Selection & Focus states (V01 / W03: accent only on focused pane; neutral gray when unfocused)
    pub accent: Hsla,
    pub active_selection_bg: Hsla,
    pub active_selection_fg: Hsla,
    pub inactive_group_bg: Hsla,
    pub inactive_sheet_bg: Hsla,
    pub editor_selection_focused: Hsla,
    pub editor_selection_unfocused: Hsla,
    pub caret_color: Hsla,
    // Semantic accents
    pub danger: Hsla,
    pub danger_fill: Hsla,
    pub accent_ink: Hsla,
    pub warning: Hsla,
    pub success: Hsla,
    pub glue_line: Hsla,
}

impl WriterTheme {
    pub fn with_contrast(mut self, high: bool) -> Self {
        if high {
            self.fg_muted = if self.dark {
                rgb(0xeaeaea)
            } else {
                rgb(0x383838)
            }
            .into();
            self.fg_marker = self.fg_muted;
            self.fg_secondary = self.fg_muted;
            self.hairline = if self.dark {
                rgb(0x999999)
            } else {
                rgb(0x707070)
            }
            .into();
            self.border_popover = self.hairline;
            self.active_selection_bg = if self.dark {
                rgb(0xb8f5dd)
            } else {
                rgb(0x073b33)
            }
            .into();
            self.active_selection_fg = self.accent_ink;
            self.accent = self.active_selection_bg;
            self.editor_selection_focused = if self.dark {
                rgba(0x7cf3ce66)
            } else {
                rgba(0x00705459)
            }
            .into();
            self.caret_color = if self.dark {
                rgb(0xffffff)
            } else {
                rgb(0x000000)
            }
            .into();
        }
        self
    }
    pub fn for_mode(dark: bool) -> Self {
        if dark {
            Self {
                dark: true,
                bg_toolbar: rgb(0x202a28).into(),
                bg_library: rgb(0x192320).into(),
                bg_sheet_list: rgb(0x1d2826).into(),
                bg_editor: rgb(0x17201f).into(),
                bg_dashboard: rgb(0x1c2725).into(),
                bg_popover: rgb(0x25312f).into(),
                bg_button: rgb(0x2c3b37).into(),
                bg_button_hover: rgb(0x354a44).into(),
                bg_code: rgb(0x1e2a2c).into(),
                hairline: rgb(0x33443f).into(),
                border_popover: rgb(0x4c625b).into(),
                fg_primary: rgb(0xe1eae4).into(),
                fg_heading: rgb(0xedf4ec).into(),
                fg_secondary: rgb(0xbfcec6).into(),
                fg_muted: rgb(0xa3b6ab).into(),
                fg_marker: rgb(0x96ada2).into(),
                accent: rgb(0x8bd9c1).into(),
                active_selection_bg: rgb(0x79c4ae).into(),
                active_selection_fg: rgb(0x0c3028).into(),
                inactive_group_bg: rgb(0x2a3c36).into(),
                inactive_sheet_bg: rgb(0x2c413b).into(),
                editor_selection_focused: rgba(0x7ad9ba4d).into(),
                editor_selection_unfocused: rgba(0xa9b9b33d).into(),
                caret_color: rgb(0x94e3c9).into(),
                danger_fill: rgb(0x992e2b).into(),
                accent_ink: rgb(0x0c3028).into(),
                danger: rgb(0xffa798).into(),
                warning: rgb(0xf3bd79).into(),
                success: rgb(0x88d5a5).into(),
                glue_line: rgb(0x7ac7b0).into(),
            }
        } else {
            Self {
                dark: false,
                bg_toolbar: rgb(0xf7f8f4).into(),
                bg_library: rgb(0xf2f4ef).into(),
                bg_sheet_list: rgb(0xf9faf6).into(),
                bg_editor: rgb(0xfdfcf9).into(),
                bg_dashboard: rgb(0xf5f7f2).into(),
                bg_popover: rgb(0xfffefa).into(),
                bg_button: rgb(0xe8ede7).into(),
                bg_button_hover: rgb(0xdce9e2).into(),
                bg_code: rgb(0xf7f3e9).into(),
                hairline: rgb(0xdfe5dd).into(),
                border_popover: rgb(0xcbd6ce).into(),
                fg_primary: rgb(0x192d31).into(),
                fg_heading: rgb(0x142d2b).into(),
                fg_secondary: rgb(0x40564f).into(),
                fg_muted: rgb(0x53675e).into(),
                fg_marker: rgb(0x60726a).into(),
                accent: rgb(0x145e55).into(),
                active_selection_bg: rgb(0x196559).into(),
                active_selection_fg: rgb(0xffffff).into(),
                inactive_group_bg: rgb(0xdfeae4).into(),
                inactive_sheet_bg: rgb(0xe3eee8).into(),
                editor_selection_focused: rgba(0x178f753b).into(),
                editor_selection_unfocused: rgba(0x6c877b30).into(),
                caret_color: rgb(0x145e55).into(),
                danger_fill: rgb(0xab3832).into(),
                accent_ink: rgb(0xffffff).into(),
                danger: rgb(0xab3832).into(),
                warning: rgb(0x924a21).into(),
                success: rgb(0x236847).into(),
                glue_line: rgb(0x347569).into(),
            }
        }
    }
}

/// Workspace measurements in logical pixels.
pub mod metrics {
    pub const TOOLBAR_HEIGHT_PX: f32 = 46.0;
    pub const LIBRARY_DEFAULT_WIDTH_PX: f32 = 236.0;
    pub const SHEET_LIST_DEFAULT_WIDTH_PX: f32 = 250.0;
    pub const DASHBOARD_DEFAULT_WIDTH_PX: f32 = 244.0;
    pub const EDITOR_BODY_WIDTH_PX: f32 = 680.0;
    pub const BODY_FONT_SIZE_PX: f32 = 16.5;
    pub const DIVIDER_HIT_WIDTH_PX: f32 = 8.0;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(color: Hsla) -> f32 {
        let c = color.to_rgb();
        let linear = |v: f32| {
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(c.r) + 0.7152 * linear(c.g) + 0.0722 * linear(c.b)
    }

    #[test]
    fn reading_and_navigation_keep_contrast_in_all_modes() {
        for dark in [false, true] {
            for high in [false, true] {
                let t = WriterTheme::for_mode(dark).with_contrast(high);
                let check = |ink, surface, target| {
                    let (a, b) = (luminance(ink), luminance(surface));
                    let ratio = (a.max(b) + 0.05) / (a.min(b) + 0.05);
                    assert!(
                        ratio >= target,
                        "{ink:?} on {surface:?} has contrast {ratio}"
                    );
                };
                check(t.fg_primary, t.bg_editor, 7.0);
                check(t.fg_marker, t.bg_editor, 4.5);
                check(t.active_selection_fg, t.active_selection_bg, 4.5);
                check(t.accent_ink, t.accent, 4.5);
                check(rgb(0xffffff).into(), t.danger_fill, 4.5);
                for surface in [
                    t.bg_library,
                    t.bg_sheet_list,
                    t.bg_dashboard,
                    t.bg_popover,
                    t.bg_toolbar,
                    t.bg_editor,
                    t.inactive_sheet_bg,
                    t.inactive_group_bg,
                ] {
                    check(t.fg_muted, surface, 4.5);
                    check(t.accent, surface, 4.5);
                    check(t.fg_secondary, surface, 4.5);
                }
            }
        }
    }
}
