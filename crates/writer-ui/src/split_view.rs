//! Saved pane visibility state used by `Ctrl+.` Hide Interface.

/// Saved pane visibility snapshot used by `Ctrl+.` Hide Interface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InterfaceVisibility {
    pub show_library: bool,
    pub show_sheet_list: bool,
    pub show_toolbar: bool,
    pub split_open: bool,
}

impl Default for InterfaceVisibility {
    fn default() -> Self {
        Self {
            show_library: true,
            show_sheet_list: true,
            show_toolbar: true,
            split_open: false,
        }
    }
}
