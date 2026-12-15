//! Changes widget for the director panel

use std::collections::HashSet;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::widgets::ListState;

use crate::factory::director::data::DirectorData;
use crate::theme::ActiveTheme;
use crate::widgets::{TreeItemType, render_compact_changes_list_with_state};

/// Render the changes section with optional focus indicator and scroll state
#[allow(clippy::too_many_arguments)]
pub fn render_with_focus(
    frame: &mut Frame,
    area: Rect,
    data: &DirectorData,
    theme: &ActiveTheme,
    focused: bool,
    _selected: Option<usize>,
    collapsed: bool,
    state: Option<&mut ListState>,
    collapsed_dirs: &HashSet<String>,
) -> Vec<TreeItemType> {
    // If collapsed, just render the header
    if collapsed {
        let total_changes: usize = data.changes.iter().map(|s| s.changes.len()).sum();
        super::panel::render_collapsed_header(
            frame,
            area,
            &theme.styles,
            super::panel::CollapsedHeader {
                title: "CHANGES",
                count: total_changes,
                hotkey: None,
                focused,
                icon_style: Some(theme.styles.text_warning),
            },
        );
        return Vec::new();
    }

    render_compact_changes_list_with_state(
        frame,
        area,
        &data.changes,
        theme,
        focused,
        state,
        collapsed_dirs,
    )
}
