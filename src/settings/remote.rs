//! 远控页在进入时收集候选，勾选不重排行，避免连续选择时目标移动。
use super::*;
use crate::remote_apps::{choices, label};

pub(super) struct RemoteLayout {
    pub button: RECT,
    pub track: RECT,
    list: RECT,
    row_h: i32,
    pub visible: usize,
}

impl RemoteLayout {
    pub fn new(content: RECT, scale: f32) -> Self {
        let px = |v: f32| (v * scale).round() as i32;
        let button = RECT {
            left: content.right - px(88.0),
            top: content.top,
            right: content.right,
            bottom: content.top + px(32.0),
        };
        let row_h = px(38.0).max(1);
        let top = button.bottom + px(12.0);
        let visible = ((content.bottom - top) / row_h).max(1) as usize;
        let list = RECT {
            top,
            bottom: top + visible as i32 * row_h,
            ..content
        };
        let track = RECT {
            left: list.right - px(10.0),
            right: list.right - px(4.0),
            top: list.top + px(6.0),
            bottom: list.bottom - px(6.0),
        };
        Self {
            button,
            track,
            list,
            row_h,
            visible,
        }
    }

    fn row(&self, i: usize) -> RECT {
        let top = self.list.top + i as i32 * self.row_h;
        RECT {
            top,
            bottom: top + self.row_h,
            right: self.track.left,
            ..self.list
        }
    }

    pub fn hit(&self, dlg: &Dlg, x: i32, y: i32) -> Hit {
        if inside(&self.button, x, y) {
            return Hit::RemoteApps;
        }
        if inside(&self.list, x, y) && x < self.track.left {
            let i = dlg.remote_scroll + ((y - self.list.top) / self.row_h) as usize;
            if i < dlg.remote_choices.len() {
                return Hit::RemoteRow(i);
            }
        }
        Hit::None
    }
}

impl Dlg {
    pub(super) fn refresh_remote(&mut self, selected: &[String]) {
        let running = crate::launch::collect_candidate_windows(self.hwnd)
            .into_iter()
            .map(|w| w.exe_name);
        self.remote_choices = choices(selected.iter().cloned().chain(running));
        self.remote_scroll = 0;
    }

    /// 文件多选和列表切换都只写入进程名，一次操作只同步一次手势钩子。
    pub(super) fn change_remote(&mut self, hit: Hit, app: &mut App, l: &RemoteLayout) {
        let selected = &mut app.settings.remote_gesture_apps;
        if let Hit::RemoteRow(i) = hit {
            let Some(name) = self.remote_choices.get(i) else {
                return;
            };
            crate::remote_apps::toggle(selected, name);
        } else {
            let mut last = None;
            for path in pick_remote_files(self.hwnd) {
                let Some(file) = path.file_name() else {
                    continue;
                };
                let name = file.to_string_lossy().to_lowercase();
                if name.ends_with(".exe")
                    && !selected
                        .iter()
                        .any(|n| crate::remote_apps::matches(n, &name))
                {
                    selected.push(name.clone());
                    last = Some(name);
                }
            }
            let Some(last) = last else { return };
            self.remote_choices = choices(
                self.remote_choices
                    .drain(..)
                    .chain(selected.iter().cloned()),
            );
            self.remote_scroll = self
                .remote_choices
                .iter()
                .position(|n| n == &last)
                .unwrap_or(0)
                .min(self.remote_choices.len().saturating_sub(l.visible));
        }
        crate::remote::set_apps(selected);
        app.store.save_settings(&app.settings);
    }
}

pub(super) fn paint(dlg: &Dlg, selected: &[String], l: &Layout, sf: &mut Surface, dc: HDC) {
    let s = dlg.scale;
    let px = |v: f32| (v * s).round() as i32;
    let rl = &l.remote;
    let hint = RECT {
        left: rl.list.left,
        right: rl.button.left - px(8.0),
        ..rl.button
    };
    draw_text(
        dc,
        "勾选的应用最大化或全屏时，右键手势交给远端处理",
        dlg.font_body,
        &hint,
        rgb(0x334155, 1.0),
        TextAlign::Left,
        true,
        false,
    );
    draw_button(
        sf,
        dc,
        &rl.button,
        "选择应用",
        dlg.font_btn,
        BtnStyle::Secondary,
        dlg.hover == Hit::RemoteApps,
        dlg.pressed == Hit::RemoteApps,
        s,
    );
    sf.fill_rrect(&rl.list, 10.0 * s, rgb(0xF8FAFC, 1.0));
    for (vi, name) in dlg
        .remote_choices
        .iter()
        .skip(dlg.remote_scroll)
        .take(rl.visible)
        .enumerate()
    {
        let row = rl.row(vi);
        let hit = Hit::RemoteRow(dlg.remote_scroll + vi);
        let hover = dlg.hover == hit;
        let pressed = dlg.pressed == hit;
        if hover || pressed {
            let bg = RECT {
                left: row.left + px(4.0),
                top: row.top + px(2.0),
                bottom: row.bottom - px(2.0),
                ..row
            };
            sf.fill_rrect(
                &bg,
                7.0 * s,
                rgb(if pressed { 0xD6E7FF } else { 0xE8F1FF }, 1.0),
            );
        }
        let cy = (row.top + row.bottom) / 2;
        let cb = RECT {
            left: row.left + px(14.0),
            right: row.left + px(30.0),
            top: cy - px(8.0),
            bottom: cy + px(8.0),
        };
        let on = selected
            .iter()
            .any(|n| crate::remote_apps::matches(n, name));
        draw_checkbox(
            sf,
            &cb,
            if on {
                CheckState::Checked
            } else {
                CheckState::Unchecked
            },
            hover,
            pressed,
            s,
        );
        let mut text = RECT {
            left: cb.right + px(12.0),
            right: row.right - px(12.0),
            ..row
        };
        if label(name) != name {
            let mid = (text.left + text.right) / 2;
            draw_text(
                dc,
                name,
                dlg.font_sub,
                &RECT { left: mid, ..text },
                rgb(0x52647D, 1.0),
                TextAlign::Right,
                true,
                false,
            );
            text.right = mid - px(6.0);
        }
        draw_text(
            dc,
            label(name),
            dlg.font_body,
            &text,
            rgb(0x111827, 1.0),
            TextAlign::Left,
            true,
            false,
        );
    }
    sf.stroke_rrect(&rl.list, 10.0 * s, s, rgb(0xDCE4EF, 1.0));
    if let Some((bar, offset)) = dlg.scrollbar(l, ScrollArea::Remote) {
        bar.draw(sf, offset, dlg.scrollbar_highlighted(ScrollArea::Remote));
    }
}

#[test]
fn remote_layout_keeps_full_rows_clear_of_button_and_scrollbar() {
    for scale in [1.0, 1.25, 1.5, 2.0] {
        let content = RECT {
            left: 0,
            top: 0,
            right: (604.0 * scale) as i32,
            bottom: (510.0 * scale) as i32,
        };
        let l = RemoteLayout::new(content, scale);
        assert!(l.visible >= 11);
        assert!(l.button.bottom < l.row(0).top);
        let last = l.row(l.visible - 1);
        assert!(last.bottom <= content.bottom && last.right <= l.track.left);
        assert!(l.track.right <= content.right && l.track.bottom <= last.bottom);
    }
}
