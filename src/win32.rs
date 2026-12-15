//! Win32 小工具：宽字符串、错误信息、路径、字体、消息参数拆分等。

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use windows::core::{w, HRESULT, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{
    CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, CreateFontW, DEFAULT_CHARSET, DEFAULT_PITCH,
    FF_DONTCARE, OUT_DEFAULT_PRECIS, HFONT,
};
use windows::Win32::System::Diagnostics::Debug::{
    FormatMessageW, FORMAT_MESSAGE_FROM_SYSTEM, FORMAT_MESSAGE_IGNORE_INSERTS,
};
use windows::Win32::UI::Shell::{FOLDERID_LocalAppData, SHGetKnownFolderPath};

/// 转为以 0 结尾的 UTF-16。
pub fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain(std::iter::once(0)).collect()
}

/// 从以 0 结尾的缓冲区取字符串。
pub fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// PWSTR -> String，并释放 Shell 分配的内存。
pub fn take_pwstr(p: PWSTR) -> String {
    let s = if p.0.is_null() { String::new() } else { unsafe { p.to_string().unwrap_or_default() } };
    unsafe { windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _)) };
    s
}

/// 把系统错误码转成可读文本。
pub fn error_text(err: u32) -> String {
    unsafe {
        let mut buf: [u16; 1024] = [0; 1024];
        let n = FormatMessageW(
            FORMAT_MESSAGE_FROM_SYSTEM | FORMAT_MESSAGE_IGNORE_INSERTS,
            None,
            err,
            0,
            PWSTR(buf.as_mut_ptr()),
            buf.len() as u32,
            None,
        );
        if n == 0 {
            return format!("错误 {err}");
        }
        from_wide(&buf).trim().to_string()
    }
}

pub fn hresult_text(hr: HRESULT) -> String {
    if hr.is_ok() {
        return String::new();
    }
    let code = hr.0 as u32;
    if (code & 0xFFFF_0000) == 0x8007_0000 {
        // WIN32 错误被包在 HRESULT 里
        error_text(code & 0xFFFF)
    } else {
        format!("HRESULT 0x{code:08X}")
    }
}

/// windows crate 的 Error 转文本。
pub fn error_string(e: windows::core::Error) -> String {
    let hr = e.code();
    hresult_text(hr)
}

pub fn last_error_text() -> String {
    error_text(unsafe { GetLastError().0 })
}

/// 当前模块实例句柄。
pub fn hinstance() -> HINSTANCE {
    HINSTANCE(unsafe { windows::Win32::System::LibraryLoader::GetModuleHandleW(None) }
        .map(|m| m.0)
        .unwrap_or(std::ptr::null_mut()))
}

/// 当前可执行文件路径。
pub fn exe_path() -> PathBuf {
    unsafe {
        let mut buf = [0u16; 1024];
        let n = windows::Win32::System::LibraryLoader::GetModuleFileNameW(None, &mut buf);
        PathBuf::from(String::from_utf16_lossy(&buf[..n as usize]))
    }
}

/// %LOCALAPPDATA%
pub fn local_app_data() -> PathBuf {
    unsafe {
        match SHGetKnownFolderPath(&FOLDERID_LocalAppData, Default::default(), None) {
            Ok(p) => PathBuf::from(take_pwstr(p)),
            Err(_) => std::env::var_os("LOCALAPPDATA")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(".")),
        }
    }
}

/// 路径是否指向一个存在的普通文件。
#[allow(dead_code)]
pub fn is_file(path: &str) -> bool {
    !path.is_empty() && Path::new(path).is_file()
}

/// 创建 GDI 字体（像素高度 = -pt*dpi/72 取整）。
pub fn create_font(dpi: u32, pt: i32, bold: bool) -> HFONT {
    let px = -((pt as i64 * dpi as i64 + 36) / 72) as i32;
    unsafe {
        CreateFontW(
            px,
            0,
            0,
            0,
            if bold { 600 } else { 400 },
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            OUT_DEFAULT_PRECIS.0 as u32,
            CLIP_DEFAULT_PRECIS.0 as u32,
            CLEARTYPE_QUALITY.0 as u32,
            (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
            w!("Microsoft YaHei UI"),
        )
    }
}

/// 给控件设置字体。
pub fn set_control_font(hwnd: HWND, font: HFONT) {
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::SendMessageW(
            hwnd,
            windows::Win32::UI::WindowsAndMessaging::WM_SETFONT,
            WPARAM(font.0 as usize),
            LPARAM(1),
        );
    }
}

/// 屏幕上某点的 DPI（取所在显示器）。
pub fn dpi_at_point(x: i32, y: i32) -> u32 {
    unsafe {
        let mon = windows::Win32::Graphics::Gdi::MonitorFromPoint(
            POINT { x, y },
            windows::Win32::Graphics::Gdi::MONITOR_DEFAULTTONEAREST,
        );
        let mut dx = 96u32;
        let mut dy = 96u32;
        if windows::Win32::UI::HiDpi::GetDpiForMonitor(
            mon,
            windows::Win32::UI::HiDpi::MDT_EFFECTIVE_DPI,
            &mut dx,
            &mut dy,
        )
        .is_ok()
        {
            return dx;
        }
        96
    }
}

/// 由客户区尺寸推算窗口外框尺寸（含标题栏）。
#[allow(dead_code)]
pub fn outer_size(cw: i32, ch: i32, style: windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE, ex: windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE) -> (i32, i32) {
    unsafe {
        let mut r = RECT { left: 0, top: 0, right: cw, bottom: ch };
        let dpi = dpi_scale_at_cursor() * 96.0;
        let _ = windows::Win32::UI::HiDpi::AdjustWindowRectExForDpi(&mut r, style, false, ex, dpi as u32);
        (r.right - r.left, r.bottom - r.top)
    }
}

/// 鼠标所在显示器的缩放比例。
pub fn dpi_scale_at_cursor() -> f32 {
    unsafe {
        let mut pt = POINT { x: 0, y: 0 };
        let _ = windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt);
        dpi_at_point(pt.x, pt.y) as f32 / 96.0
    }
}

/// 取窗口 DPI（未就绪时回退 96）。
pub fn window_dpi(hwnd: HWND) -> u32 {
    let d = unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd) };
    if d == 0 {
        96
    } else {
        d
    }
}

// ---------- lParam / wParam 拆分 ----------

pub fn loword(v: usize) -> u16 {
    (v & 0xFFFF) as u16
}
pub fn hiword(v: usize) -> u16 {
    ((v >> 16) & 0xFFFF) as u16
}
pub fn get_x_lparam(l: isize) -> i32 {
    (l & 0xFFFF) as u16 as i16 as i32
}
pub fn get_y_lparam(l: isize) -> i32 {
    ((l >> 16) & 0xFFFF) as u16 as i16 as i32
}
pub fn get_wheel_delta(w: usize) -> i16 {
    hiword(w) as i16
}

/// 为无边框弹窗启用 Windows 11 原生圆角与阴影。
pub fn enable_rounded_window(hwnd: HWND) {
    use windows::Win32::Graphics::Dwm::{
        DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE,
        DWMWCP_ROUND,
    };
    use windows::Win32::UI::Controls::MARGINS;
    unsafe {
        let pref = DWMWCP_ROUND.0 as u32;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &pref as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        );
        // 扩展 1px 底边帧以获得 Windows 11 原生窗口投影
        let margins = MARGINS {
            cxLeftWidth: 0,
            cxRightWidth: 0,
            cyTopHeight: 0,
            cyBottomHeight: 1,
        };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
    }
}

/// 在当前进程仍持有前台权限时放行后续被启动或唤醒的进程切换前台窗口，避免新软件被旧窗口遮挡。
pub fn allow_foreground_handoff() {
    use windows::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, ASFW_ANY};
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
}

/// 在资源管理器中选中文件或打开目录/链接。
pub fn open_shell_path(verb: &str, file: &str, params: Option<&str>) {
    use windows::core::PCWSTR;
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    allow_foreground_handoff();
    unsafe {
        let wv = wide(verb);
        let wf = wide(file);
        let wp = params.map(wide);
        let _ = ShellExecuteW(
            None,
            PCWSTR(wv.as_ptr()),
            PCWSTR(wf.as_ptr()),
            wp.as_ref().map(|v| PCWSTR(v.as_ptr())).unwrap_or(PCWSTR::null()),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

/// 打开多文件选择对话框，返回选中的 `.exe` / `.lnk` 路径列表。
pub fn pick_app_files(owner: HWND) -> Vec<PathBuf> {
    pick_program_files(owner, "程序 (*.exe;*.lnk)\0*.exe;*.lnk\0所有文件 (*.*)\0*.*\0\0")
}

/// 远控按进程文件名识别，不接收快捷方式名。
pub fn pick_remote_files(owner: HWND) -> Vec<PathBuf> {
    pick_program_files(owner, "程序 (*.exe)\0*.exe\0\0")
}

fn pick_program_files(owner: HWND, filter: &str) -> Vec<PathBuf> {
    use windows::core::{w, PCWSTR};
    use windows::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, OFN_ALLOWMULTISELECT, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY,
        OPENFILENAMEW,
    };
    let mut buf = vec![0u16; 16384];
    let wfilter: Vec<u16> = filter.encode_utf16().collect();
    let mut ofn = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: PCWSTR(wfilter.as_ptr()),
        lpstrFile: windows::core::PWSTR(buf.as_mut_ptr()),
        nMaxFile: buf.len() as u32,
        lpstrTitle: w!("选择要添加的程序"),
        Flags: OFN_EXPLORER | OFN_ALLOWMULTISELECT | OFN_FILEMUSTEXIST | OFN_HIDEREADONLY,
        ..Default::default()
    };
    unsafe {
        if !GetOpenFileNameW(&mut ofn).as_bool() {
            return Vec::new();
        }
    }
    // 解析多选缓冲区：单选时仅 1 个以 0 结尾的路径；多选时先是目录，后续为文件名，以双 0 结尾
    let mut parts = Vec::new();
    let mut start = 0usize;
    for i in 0..buf.len() {
        if buf[i] == 0 {
            if i == start {
                break;
            }
            parts.push(String::from_utf16_lossy(&buf[start..i]));
            start = i + 1;
        }
    }
    if parts.is_empty() {
        Vec::new()
    } else if parts.len() == 1 {
        vec![PathBuf::from(&parts[0])]
    } else {
        let dir = PathBuf::from(&parts[0]);
        parts[1..].iter().map(|name| dir.join(name)).collect()
    }
}

/// 稳定的 FNV-1a 64 位哈希（用于图标和壁纸缓存文件名）。
pub fn fnv1a64(data: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in data {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// 检测当前进程是否处于管理员（高完整性级别）权限。
pub fn is_process_elevated() -> bool {
    use std::sync::OnceLock;
    use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    static ELEVATED: OnceLock<bool> = OnceLock::new();
    *ELEVATED.get_or_init(|| unsafe {
        let mut tok = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok).is_err() {
            return false;
        }
        let mut elev = TOKEN_ELEVATION::default();
        let mut ret_len = 0u32;
        let ok = GetTokenInformation(
            tok,
            TokenElevation,
            Some(&mut elev as *mut _ as *mut _),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        )
        .is_ok();
        let _ = CloseHandle(tok);
        ok && elev.TokenIsElevated != 0
    })
}

/// 获取当前进程令牌对应的用户 SID 字符串（例如 `S-1-5-21-...`）。
pub fn current_user_sid() -> Option<String> {
    use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    unsafe {
        let mut tok = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok).is_err() {
            return None;
        }
        let mut need = 0u32;
        let _ = GetTokenInformation(tok, TokenUser, None, 0, &mut need);
        if need == 0 {
            let _ = CloseHandle(tok);
            return None;
        }
        let mut buf = vec![0u8; need as usize];
        let ok = GetTokenInformation(
            tok,
            TokenUser,
            Some(buf.as_mut_ptr() as *mut _),
            need,
            &mut need,
        )
        .is_ok();
        let _ = CloseHandle(tok);
        if !ok {
            return None;
        }
        let tu = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut sid_pwstr = PWSTR::null();
        if ConvertSidToStringSidW(tu.User.Sid, &mut sid_pwstr).is_err() || sid_pwstr.0.is_null() {
            return None;
        }
        let sid = sid_pwstr.to_string().ok();
        let _ = LocalFree(HLOCAL(sid_pwstr.0 as *mut _));
        sid
    }
}

/// 当程序以管理员权限运行时，放行低权限进程（如资源管理器、Quicker）发来的指定窗口消息。
pub fn allow_uipi_messages(hwnd: HWND, msgs: &[u32]) {
    use windows::Win32::UI::WindowsAndMessaging::{ChangeWindowMessageFilterEx, MSGFLT_ALLOW};

    if !is_process_elevated() || hwnd.is_invalid() {
        return;
    }
    unsafe {
        for &msg in msgs {
            if msg != 0 {
                let _ = ChangeWindowMessageFilterEx(hwnd, msg, MSGFLT_ALLOW, None);
            }
        }
    }
}

/// 重启切换权限时等待旧进程退出，避免单实例互斥锁竞态拦截新实例。
pub fn wait_for_process_exit(pid: u32, timeout_ms: u32) {
    use windows::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE};

    if pid == 0 || pid == std::process::id() {
        return;
    }
    unsafe {
        if let Ok(handle) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            let _ = WaitForSingleObject(handle, timeout_ms);
            let _ = CloseHandle(handle);
        }
    }
}

/// 经由当前桌面 Explorer 进程启动目标程序，使已提权的 WinLaunchpad 仍能以普通权限打开应用或重启自身。
pub fn shell_execute_unelevated(
    file: &str,
    args: Option<&str>,
    dir: Option<&str>,
    verb: Option<&str>,
    show: i32,
) -> Result<(), String> {
    use windows::core::{Interface, BSTR, VARIANT};
    use windows::Win32::System::Com::{
        CoAllowSetForegroundWindow, CoCreateInstance, CoInitializeEx, CoUninitialize,
        IServiceProvider, CLSCTX_ALL, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, IDispatch,
    };
    use windows::Win32::UI::Shell::{
        IShellBrowser, IShellDispatch2, IShellFolderViewDual, IShellView, IShellWindows,
        ShellWindows, SID_STopLevelBrowser, SVGIO_BACKGROUND, SWC_DESKTOP, SWFO_NEEDDISPATCH,
    };

    unsafe {
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        let need_uninit = hr.is_ok();
        let res = (|| -> windows::core::Result<()> {
            let shell_windows: IShellWindows =
                CoCreateInstance(&ShellWindows, None, CLSCTX_ALL)?;
            // 0 = CSIDL_DESKTOP，定位桌面 Shell 视图以便沿用 Explorer 的普通用户令牌
            let vt_loc = VARIANT::from(0i32);
            let vt_empty = VARIANT::default();
            let mut hwnd = 0i32;
            let disp = shell_windows.FindWindowSW(
                &vt_loc,
                &vt_empty,
                SWC_DESKTOP,
                &mut hwnd,
                SWFO_NEEDDISPATCH,
            )?;
            let sp: IServiceProvider = disp.cast()?;
            let browser: IShellBrowser = sp.QueryService(&SID_STopLevelBrowser)?;
            let view: IShellView = browser.QueryActiveShellView()?;
            let bg: IDispatch = view.GetItemObject(SVGIO_BACKGROUND)?;
            let folder_view: IShellFolderViewDual = bg.cast()?;
            let app_disp = folder_view.Application()?;
            let shell_dispatch: IShellDispatch2 = app_disp.cast()?;
            // 通过 COM 代理向 Explorer 传递前台激活权限，避免拉起的程序被原窗口压在底层
            let _ = CoAllowSetForegroundWindow(&shell_dispatch, None);
            shell_dispatch.ShellExecute(
                &BSTR::from(file),
                &VARIANT::from(args.unwrap_or("")),
                &VARIANT::from(dir.unwrap_or("")),
                &VARIANT::from(verb.unwrap_or("")),
                &VARIANT::from(show),
            )
        })();
        if need_uninit {
            CoUninitialize();
        }
        res.map_err(error_string)
    }
}

/// 通过 UAC 请求以管理员身份重新启动当前程序。
pub fn relaunch_elevated(args: &str) -> Result<(), String> {
    use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NO_CONSOLE, SHELLEXECUTEINFOW};
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let exe = exe_path();
    let dir = exe.parent().map(|p| p.to_path_buf());
    let w_exe = wide(&exe);
    let w_args = wide(args);
    let w_dir = dir.as_ref().map(wide);
    let mut sei = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NO_CONSOLE,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(w_exe.as_ptr()),
        lpParameters: if args.is_empty() {
            PCWSTR::null()
        } else {
            PCWSTR(w_args.as_ptr())
        },
        lpDirectory: w_dir
            .as_ref()
            .map(|d| PCWSTR(d.as_ptr()))
            .unwrap_or(PCWSTR::null()),
        nShow: SW_SHOWNORMAL.0 as i32,
        ..Default::default()
    };
    unsafe {
        if ShellExecuteExW(&mut sei).is_ok() {
            return Ok(());
        }
        let err = GetLastError();
        if err == ERROR_CANCELLED {
            Err("已取消管理员权限授权".into())
        } else {
            Err(error_text(err.0))
        }
    }
}

/// 从管理员进程降权以普通用户权限重新启动当前程序。
pub fn relaunch_unelevated(args: &str) -> Result<(), String> {
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let exe = exe_path();
    let exe_str = exe.to_string_lossy().into_owned();
    let dir_str = exe.parent().map(|p| p.to_string_lossy().into_owned());
    shell_execute_unelevated(
        &exe_str,
        (!args.is_empty()).then_some(args),
        dir_str.as_deref(),
        None,
        SW_SHOWNORMAL.0,
    )
}

/// 读取 Windows 个性化主题注册表中的 DWORD 值。
fn read_personalize_dword(value_name: PCWSTR) -> Option<u32> {
    use windows::Win32::System::Registry::{
        RegGetValueW, HKEY_CURRENT_USER, REG_VALUE_TYPE, RRF_RT_REG_DWORD,
    };

    let mut val = 0u32;
    let mut ty = REG_VALUE_TYPE(0);
    let mut size = std::mem::size_of::<u32>() as u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            value_name,
            RRF_RT_REG_DWORD,
            Some(&mut ty),
            Some(&mut val as *mut u32 as *mut _),
            Some(&mut size),
        )
    };
    if r == ERROR_SUCCESS && size == std::mem::size_of::<u32>() as u32 {
        Some(val)
    } else {
        None
    }
}

/// 根据注册表应用主题与系统主题标志判断是否处于深色模式（0 表示深色，1 表示浅色）。
fn dark_theme_from_reg_values(apps_use_light: Option<u32>, system_uses_light: Option<u32>) -> bool {
    matches!(apps_use_light.or(system_uses_light), Some(0))
}

/// 检测当前 Windows 系统是否处于深色（黑色）主题。
pub fn is_dark_theme() -> bool {
    dark_theme_from_reg_values(
        read_personalize_dword(w!("AppsUseLightTheme")),
        read_personalize_dword(w!("SystemUsesLightTheme")),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dark_theme_detection_prioritizes_app_theme_and_falls_back() {
        assert!(dark_theme_from_reg_values(Some(0), Some(1)));
        assert!(!dark_theme_from_reg_values(Some(1), Some(0)));
        assert!(dark_theme_from_reg_values(None, Some(0)));
        assert!(!dark_theme_from_reg_values(None, Some(1)));
        assert!(!dark_theme_from_reg_values(None, None));
        let _ = is_dark_theme();
    }
}
