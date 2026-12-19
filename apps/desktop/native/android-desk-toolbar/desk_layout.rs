// SPDX-License-Identifier: Apache-2.0
use std::ffi::{c_char, c_void, CStr};
use std::slice;

const MAX_APPS: usize = 1200;
const RAIL: i32 = 47;
const TITLE_BAR: i32 = 36;
const NAV_BAR: i32 = 40;
const APP_STEP: i32 = 42;
const TILE_HEIGHT: i32 = 94;

#[repr(C)]
pub struct AppEntry {
    package: [c_char; 201],
    label: [c_char; 81],
    state: i32,
    icon_checked: bool,
    icon: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Rect {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

impl Rect {
    fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }
}

#[repr(C)]
pub struct Layout {
    w: i32,
    h: i32,
    grouped_count: i32,
    rail_apps: i32,
    visible: i32,
    matched: i32,
    matches: [i32; MAX_APPS],
    grid: Rect,
    title: Rect,
    columns: i32,
    search: Rect,
    tools: Rect,
    first_row: i32,
    dock_offset: i32,
    active: i32,
}

fn contains_ascii(text: &[c_char], query: &[u8]) -> bool {
    query.is_empty()
        || text.split(|&ch| ch == 0).next().is_some_and(|text| {
            text.windows(query.len()).any(|window| {
                window
                    .iter()
                    .zip(query)
                    .all(|(&ch, key)| (ch as u8).eq_ignore_ascii_case(key))
            })
        })
}

#[no_mangle]
pub extern "C" fn meshdrop_desk_inset(w: i32, h: i32) -> i32 {
    if w >= 220 && h >= 245 {
        RAIL
    } else {
        0
    }
}

#[no_mangle]
pub extern "C" fn meshdrop_desk_top_inset(w: i32, h: i32) -> i32 {
    if meshdrop_desk_inset(w, h) == 0 {
        0
    } else {
        TITLE_BAR
    }
}

#[no_mangle]
pub extern "C" fn meshdrop_desk_control(tools: Rect, grouped: bool, index: i32) -> Rect {
    let count = if grouped { 3 } else { 2 };
    let start = tools.w * index / count;
    let end = tools.w * (index + 1) / count;
    Rect::new(
        tools.x + start + 2,
        tools.y + 1,
        end - start - 4,
        tools.h - 2,
    )
}

fn layout(
    w: i32,
    h: i32,
    apps: &[AppEntry],
    picker_open: bool,
    grouped_window: bool,
    custom_frame: bool,
    searching: bool,
    query: &[u8],
    first_row: i32,
    dock_offset: i32,
    last_active: i32,
) -> Layout {
    let inset = if w >= 590 { 16 } else { 8 };
    let grid = Rect::new(
        RAIL + inset,
        TITLE_BAR + inset,
        w - RAIL - 2 * inset,
        h - TITLE_BAR - NAV_BAR - 2 * inset,
    );
    let columns = (grid.w / 101).max(1);
    let window_controls = if custom_frame { 90 } else { 0 };
    let tool_area = w - window_controls;
    let wanted = if grouped_window { 266 } else { 182 };
    let tools_w = wanted.min((tool_area - 50).max(1));
    let grouped = apps.iter().take_while(|app| app.state != 0);
    let grouped_count = grouped.clone().count() as i32;
    let active = grouped
        .enumerate()
        .find(|(_, app)| app.state == 2)
        .map_or(-1, |(i, _)| i as i32);
    let rail_apps = ((h - TITLE_BAR - NAV_BAR - 56) / APP_STEP).max(0);
    let mut dock_offset = dock_offset.clamp(0, (grouped_count - rail_apps).max(0));
    if active >= 0 && active != last_active && rail_apps != 0 {
        dock_offset = dock_offset.clamp((active - rail_apps + 1).max(0), active);
    }

    let mut result = Layout {
        w,
        h,
        grouped_count,
        rail_apps,
        visible: 0,
        matched: 0,
        matches: [0; MAX_APPS],
        grid,
        title: Rect::new(0, 0, w, TITLE_BAR),
        columns,
        search: Rect::new(grid.x + 10, grid.y + 6, (grid.w - 20).min(360), 33),
        tools: Rect::new(tool_area - tools_w, 2, tools_w, TITLE_BAR - 4),
        first_row: 0,
        dock_offset,
        active,
    };
    if picker_open {
        for (index, app) in apps.iter().enumerate() {
            if contains_ascii(&app.label, query) || contains_ascii(&app.package, query) {
                result.matches[result.matched as usize] = index as i32;
                result.matched += 1;
            }
        }
        let rows = ((result.grid.h
            - if searching || !query.is_empty() {
                49
            } else {
                14
            })
            / TILE_HEIGHT)
            .max(1);
        let total_rows = (result.matched + columns - 1) / columns;
        result.first_row = first_row.clamp(0, (total_rows - rows).max(0));
        result.visible = (rows * columns).min(result.matched - result.first_row * columns);
    }
    result
}

/// The SDL client passes a live catalog and a NUL-terminated search string for this call.
#[no_mangle]
pub unsafe extern "C" fn meshdrop_desk_layout(
    w: i32,
    h: i32,
    apps: *const AppEntry,
    count: usize,
    picker_open: bool,
    grouped_window: bool,
    custom_frame: bool,
    searching: bool,
    query: *const c_char,
    first_row: i32,
    dock_offset: i32,
    last_active: i32,
) -> Layout {
    let apps = unsafe { slice::from_raw_parts(apps, count.min(MAX_APPS)) };
    let query = unsafe { CStr::from_ptr(query) }.to_bytes();
    layout(
        w,
        h,
        apps,
        picker_open,
        grouped_window,
        custom_frame,
        searching,
        query,
        first_row,
        dock_offset,
        last_active,
    )
}

#[no_mangle]
pub extern "C" fn meshdrop_desk_tile(grid: Rect, columns: i32, index: i32, search: bool) -> Rect {
    let width = grid.w / columns;
    let row_top = if search { 46 } else { 9 };
    Rect::new(
        grid.x + (index % columns) * width + 3,
        grid.y + row_top + index / columns * TILE_HEIGHT,
        width - 6,
        TILE_HEIGHT - 4,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(label: &str, package: &str, state: i32) -> AppEntry {
        let mut result = AppEntry {
            package: [0; 201],
            label: [0; 81],
            state,
            icon_checked: false,
            icon: std::ptr::null_mut(),
        };
        for (slot, ch) in result.package.iter_mut().zip(package.bytes()) {
            *slot = ch as c_char;
        }
        for (slot, ch) in result.label.iter_mut().zip(label.bytes()) {
            *slot = ch as c_char;
        }
        result
    }

    #[test]
    fn matches_package_or_app_name_and_keeps_layout_compact() {
        let apps = [
            entry("Camera", "com.phone.camera", 2),
            entry("Gallery", "com.phone.gallery", 1),
            entry("Files", "com.example.filemanager", 0),
        ];
        let result = layout(1280, 720, &apps, true, true, true, false, b"", 20, 0, -1);
        assert_eq!(
            (result.visible, result.first_row, result.grouped_count),
            (3, 0, 2)
        );
        assert!(result.columns > 8);
        let remote = layout(
            1280, 720, &apps, true, true, true, false, b"MANAGER", 0, 0, -1,
        );
        assert_eq!(remote.matched, 1);
        assert_eq!(remote.matches[0], 2);
    }

    #[test]
    fn keeps_the_left_rail_narrow_and_tiles_within_the_window() {
        assert_eq!(meshdrop_desk_inset(1280, 720), 47);
        assert_eq!(meshdrop_desk_inset(219, 245), 0);
        let compact = layout(360, 320, &[], true, true, true, false, b"", 0, 0, -1);
        let tile = meshdrop_desk_tile(compact.grid, compact.columns, 0, false);
        assert_eq!(compact.columns, 2);
        assert!(tile.y + tile.h <= compact.grid.y + compact.grid.h);
    }
}
