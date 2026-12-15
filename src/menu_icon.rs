//! 托盘与启动台共用 16 dp 线性图标，沿用菜单前景色，不依赖系统图标字体。
use crate::ui::{Rgba, Surface};
use windows::Win32::Foundation::RECT;

#[derive(Clone, Copy)]
pub enum Icon {
    Grid,
    Collapse,
    Refresh,
    Update,
    Settings,
    Exit,
    Open,
    Location,
    Remove,
    Add,
    NewFolder,
    Folder,
    Rename,
    Delete,
    MoveOut,
    Close,
}

impl Icon {
    pub fn draw(self, sf: &mut Surface, row: &RECT, s: f32, color: Rgba) {
        let x = row.left as f32 + 18.0 * s;
        let y = (row.top + row.bottom) as f32 * 0.5;
        let w = 1.45 * s;
        // 以图标中心为原点，折线端点由 Surface 抗锯齿处理。
        let path = |sf: &mut Surface, points: &[(i8, i8)]| {
            for pair in points.windows(2) {
                let [(a, b), (c, d)] = [pair[0], pair[1]];
                sf.thick_line(
                    x + a as f32 * s,
                    y + b as f32 * s,
                    x + c as f32 * s,
                    y + d as f32 * s,
                    w,
                    color,
                );
            }
        };
        let arc = |sf: &mut Surface, start: f32, end: f32| {
            let point = |i: i32| {
                let angle = (start + (end - start) * i as f32 / 28.0).to_radians();
                (x + 6.0 * s * angle.cos(), y + 6.0 * s * angle.sin())
            };
            for i in 0..28 {
                let (a, b) = point(i);
                let (c, d) = point(i + 1);
                sf.thick_line(a, b, c, d, w, color);
            }
        };
        use Icon::*;
        match self {
            Grid => {
                for dx in [-3.5, 3.5] {
                    for dy in [-3.5, 3.5] {
                        let rect = RECT {
                            left: (x + (dx - 2.5) * s).round() as i32,
                            right: (x + (dx + 2.5) * s).round() as i32,
                            top: (y + (dy - 2.5) * s).round() as i32,
                            bottom: (y + (dy + 2.5) * s).round() as i32,
                        };
                        sf.fill_rrect(&rect, 1.4 * s, color);
                    }
                }
            }
            Collapse => {
                path(sf, &[(-5, -2), (0, 3), (5, -2)]);
                path(sf, &[(-6, 6), (6, 6)]);
            }
            Refresh => {
                arc(sf, 0.0, 310.0);
                path(sf, &[(1, -4), (5, -4), (5, -8)]);
            }
            Update => {
                path(sf, &[(0, -7), (0, 2)]);
                path(sf, &[(-4, -2), (0, 2), (4, -2)]);
                path(sf, &[(-6, 2), (-6, 6), (6, 6), (6, 2)]);
            }
            Settings => {
                for (dy, dx) in [(-4, -2), (3, 3)] {
                    path(sf, &[(-7, dy), (dx - 2, dy)]);
                    path(sf, &[(dx + 2, dy), (7, dy)]);
                    sf.stroke_circle(x + dx as f32 * s, y + dy as f32 * s, 2.0 * s, w, color);
                }
            }
            Exit => {
                arc(sf, -55.0, 235.0);
                path(sf, &[(0, -7), (0, 0)]);
            }
            Open => {
                path(sf, &[(-1, -5), (-6, -5), (-6, 6), (5, 6), (5, 1)]);
                path(sf, &[(-1, 1), (6, -6)]);
                path(sf, &[(1, -6), (6, -6), (6, -1)]);
            }
            Location => {
                sf.stroke_circle(x - 1.5 * s, y - 1.5 * s, 4.7 * s, w, color);
                path(sf, &[(2, 2), (6, 6)]);
                sf.fill_circle(x - 1.5 * s, y - 1.5 * s, 1.3 * s, color);
            }
            Remove | Add => {
                sf.stroke_circle(x, y, 6.3 * s, w, color);
                path(sf, &[(-3, 0), (3, 0)]);
                if matches!(self, Add) {
                    path(sf, &[(0, -3), (0, 3)]);
                }
            }
            Folder | NewFolder => {
                path(
                    sf,
                    &[
                        (-7, 5),
                        (-7, -5),
                        (-2, -5),
                        (0, -3),
                        (7, -3),
                        (7, 5),
                        (-7, 5),
                    ],
                );
                if matches!(self, NewFolder) {
                    path(sf, &[(-2, 1), (2, 1)]);
                    path(sf, &[(0, -1), (0, 3)]);
                } else {
                    path(sf, &[(-7, 0), (7, 0)]);
                }
            }
            Rename => {
                path(sf, &[(-6, 6), (-5, 2), (3, -6), (6, -3), (-2, 5), (-6, 6)]);
                path(sf, &[(1, -4), (4, -1)]);
            }
            Delete => {
                path(sf, &[(-5, -3), (-4, 6), (4, 6), (5, -3)]);
                path(sf, &[(-7, -4), (7, -4)]);
                path(sf, &[(-2, -6), (2, -6)]);
                for dx in [-1.5, 1.5] {
                    sf.thick_line(x + dx * s, y - s, x + dx * s, y + 3.0 * s, w, color);
                }
            }
            MoveOut => {
                path(sf, &[(0, -6), (-6, -6), (-6, 6), (0, 6)]);
                path(sf, &[(-2, 0), (7, 0)]);
                path(sf, &[(3, -4), (7, 0), (3, 4)]);
            }
            Close => {
                path(sf, &[(-5, -5), (5, 5)]);
                path(sf, &[(-5, 5), (5, -5)]);
            }
        }
    }
}

#[test]
fn menu_icons_are_distinct_on_light_and_dark_surfaces() {
    use crate::ui::rgb;
    use Icon::*;
    let icons = [
        Grid, Collapse, Refresh, Update, Settings, Exit, Open, Location, Remove, Add, NewFolder,
        Folder, Rename, Delete, MoveOut, Close,
    ];
    let mut px = vec![0u32; 1152 * 128];
    let mut sf = Surface {
        w: 1152,
        h: 128,
        ptr: px.as_mut_ptr(),
        clip: None,
    };
    for (top, bg, fg) in [(0, 0xF9F9F9, 0x37475F), (64, 0x222938, 0xFFFFFF)] {
        let mut seen = std::collections::HashSet::new();
        for (i, icon) in icons.iter().enumerate() {
            let left = i as i32 * 72;
            let row = RECT {
                left,
                top,
                right: left + 72,
                bottom: top + 64,
            };
            sf.fill_rect(&row, rgb(bg, 1.0));
            icon.draw(&mut sf, &row, 2.0, rgb(fg, 1.0));
            let shape: Vec<_> = px
                .chunks(1152)
                .skip(top as usize)
                .take(64)
                .flat_map(|line| &line[i * 72..i * 72 + 72])
                .map(|v| v & 0xffffff)
                .collect();
            assert!(shape.iter().filter(|&&v| v != bg).count() > 64);
            assert!(seen.insert(shape));
        }
    }
}
