//! 在右键按下时决定是否交由远控客户端转发，后续移动和松开不再查询窗口。
use std::sync::Mutex;
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONULL,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetAncestor, GetWindowRect, GetWindowThreadProcessId, IsZoomed, WindowFromPoint, GA_ROOT,
};

/// 只匹配控制端进程名，不按标题猜测，避免浏览器中的同名网页误触发。
pub fn default_apps() -> Vec<String> {
    [
        "mstsc.exe",
        "msrdc.exe",
        "todesk.exe",
        "todesk_remote.exe",
        "sunloginclient.exe",
        "sunloginremote.exe",
        "uuremote.exe",
        "uuremoteclient.exe",
        "rustdesk.exe",
        "anydesk.exe",
        "teamviewer.exe",
        "teamviewer_desktop.exe",
        "raylink.exe",
        "vncviewer.exe",
        "tvnviewer.exe",
        "parsecd.exe",
    ]
    .into_iter()
    .map(String::from)
    .collect()
}

// 设置线程只替换列表，钩子线程不读文件、不枚举进程。
static APPS: Mutex<Vec<String>> = Mutex::new(Vec::new());

pub fn set_apps(apps: &[String]) {
    let names = apps.to_vec();
    if let Ok(mut current) = APPS.lock() {
        *current = names;
    }
}

/// 无边框窗口可能未设置最大化标志，兼容覆盖整个屏幕或工作区的自绘客户端。
fn covers(window: RECT, area: RECT) -> bool {
    area.right > area.left
        && area.bottom > area.top
        && window.left <= area.left
        && window.top <= area.top
        && window.right >= area.right
        && window.bottom >= area.bottom
}

/// 按落点找顶层窗口，兼容尚未激活的远控窗口及多屏上的独立本地操作。
pub fn passthrough(pt: POINT) -> bool {
    unsafe {
        let root = GetAncestor(WindowFromPoint(pt), GA_ROOT);
        if root.is_invalid() {
            return false;
        }
        if !IsZoomed(root).as_bool() {
            let mut rect = RECT::default();
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let monitor = MonitorFromPoint(pt, MONITOR_DEFAULTTONULL);
            if GetWindowRect(root, &mut rect).is_err()
                || !GetMonitorInfoW(monitor, &mut info).as_bool()
                || !(covers(rect, info.rcMonitor) || covers(rect, info.rcWork))
            {
                return false;
            }
        }
        // 仅对符合尺寸的窗口查询一次进程名，读取失败时保留本机手势。
        let mut pid = 0;
        GetWindowThreadProcessId(root, Some(&mut pid));
        if pid == 0 || pid == std::process::id() {
            return false;
        }
        let name = crate::launch::process_exe_name(pid);
        !name.is_empty() && APPS.lock().is_ok_and(|apps| apps.contains(&name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fullscreen_on_negative_origin_monitor() {
        let screen = RECT {
            left: -1920,
            top: -100,
            right: 0,
            bottom: 980,
        };
        let work = RECT {
            bottom: 940,
            ..screen
        };
        assert!(covers(screen, screen));
        assert!(covers(work, work));
        assert!(!covers(work, screen));
        assert!(covers(
            RECT {
                right: 1920,
                ..screen
            },
            screen
        ));
        assert!(!covers(
            RECT {
                left: -960,
                ..screen
            },
            work
        ));
        assert!(!covers(screen, RECT::default()));
    }
}
