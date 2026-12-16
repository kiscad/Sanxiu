//! Centralized Ulysses-calibrated visual theme tokens (V01–V08).
//!
//! Light theme calibrates to M1/H3 (crisp `#FFFFFF` paper & sheet list, `#F4F4F4` library sidebar,
//! `#252525` prose & headings, neutral `#DCDCDC` inactive selection, accent `#2563EB` reserved
//! strictly for active focus & interactive links).
//! Dark theme calibrates to M2 (`#1E1E1E` paper, `#252526` chrome, `#E8E8E8` prose & headings).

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
    pub warning: Hsla,
    pub success: Hsla,
    pub material_band: Hsla,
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
            self.active_selection_bg = rgb(0x164db6).into();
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
                bg_toolbar: rgb(0x262626).into(),
                bg_library: rgb(0x202022).into(),
                bg_sheet_list: rgb(0x242426).into(),
                bg_editor: rgb(0x1e1e1e).into(),
                bg_dashboard: rgb(0x222224).into(),
                bg_popover: rgb(0x2b2b2e).into(),
                bg_button: rgb(0x323236).into(),
                bg_button_hover: rgb(0x3d3d42).into(),
                bg_code: rgb(0x18181b).into(),
                hairline: rgb(0x333336).into(),
                border_popover: rgb(0x45454a).into(),
                fg_primary: rgb(0xe8e8e8).into(),
                fg_heading: rgb(0xf2f2f2).into(),
                fg_secondary: rgb(0xb0b0b5).into(),
                fg_muted: rgb(0x888890).into(),
                fg_marker: rgb(0x6e6e76).into(),
                accent: rgb(0x3b82f6).into(),
                active_selection_bg: rgb(0x2563eb).into(),
                active_selection_fg: rgb(0xffffff).into(),
                inactive_group_bg: rgb(0x343438).into(),
                inactive_sheet_bg: rgb(0x38383d).into(),
                editor_selection_focused: rgba(0x3b82f655).into(),
                editor_selection_unfocused: rgba(0x88889038).into(),
                caret_color: rgb(0x60a5fa).into(),
                danger: rgb(0xef4444).into(),
                warning: rgb(0xf59e0b).into(),
                success: rgb(0x22c55e).into(),
                material_band: rgb(0xd97706).into(),
                glue_line: rgb(0x60a5fa).into(),
            }
        } else {
            Self {
                dark: false,
                bg_toolbar: rgb(0xf6f6f6).into(),
                bg_library: rgb(0xf0f0f0).into(),
                bg_sheet_list: rgb(0xffffff).into(),
                bg_editor: rgb(0xffffff).into(),
                bg_dashboard: rgb(0xf6f6f6).into(),
                bg_popover: rgb(0xffffff).into(),
                bg_button: rgb(0xe8e8e8).into(),
                bg_button_hover: rgb(0xdcdcdc).into(),
                bg_code: rgb(0xf5f5f5).into(),
                hairline: rgb(0xe6e6e6).into(),
                border_popover: rgb(0xd4d4d4).into(),
                fg_primary: rgb(0x252525).into(),
                fg_heading: rgb(0x1a1a1a).into(),
                fg_secondary: rgb(0x525252).into(),
                fg_muted: rgb(0x696969).into(),
                fg_marker: rgb(0x9a9a9a).into(),
                accent: rgb(0x2563eb).into(),
                active_selection_bg: rgb(0x2563eb).into(),
                active_selection_fg: rgb(0xffffff).into(),
                inactive_group_bg: rgb(0xdadada).into(),
                inactive_sheet_bg: rgb(0xe5e5e5).into(),
                editor_selection_focused: rgba(0x2563eb38).into(),
                editor_selection_unfocused: rgba(0x9a9a9a30).into(),
                caret_color: rgb(0x2563eb).into(),
                danger: rgb(0xdc2626).into(),
                warning: rgb(0xd97706).into(),
                success: rgb(0x16a34a).into(),
                material_band: rgb(0xf59e0b).into(),
                glue_line: rgb(0x3b82f6).into(),
            }
        }
    }
}

/// Default layout measurements calibrated against Mac M1/M2/M4 screenshots (Section 5.1–5.2).
pub mod metrics {
    pub const TOOLBAR_HEIGHT_PX: f32 = 46.0;
    pub const LIBRARY_DEFAULT_WIDTH_PX: f32 = 236.0;
    pub const SHEET_LIST_DEFAULT_WIDTH_PX: f32 = 250.0;
    pub const DASHBOARD_DEFAULT_WIDTH_PX: f32 = 244.0;
    pub const EDITOR_BODY_WIDTH_PX: f32 = 680.0;
    pub const BODY_FONT_SIZE_PX: f32 = 16.5;
    pub const DIVIDER_HIT_WIDTH_PX: f32 = 8.0;
}
