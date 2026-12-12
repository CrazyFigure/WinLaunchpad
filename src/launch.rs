//! 启动应用：桌面程序/快捷方式走 ShellExecuteExW，打包应用优先 Shell 激活，失败时回退到
//! IApplicationActivationManager；并在启动前后显式传递前台激活权限及追踪新窗口置顶，
//! 避免被原前台窗口遮挡。调用在短时线程里执行，避免 Shell 偶发阻塞卡住界面。

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::System::Com::{
    CoAllowSetForegroundWindow, CoCreateInstance, CoInitializeEx, CoUninitialize,
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
};
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentThreadId, GetProcessId, OpenProcess, QueryFullProcessImageNameW,
    WaitForSingleObject, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Shell::{
    ApplicationActivationManager, IApplicationActivationManager, ShellExecuteExW, AO_NONE,
    SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SEE_MASK_NO_CONSOLE, SHELLEXECUTEINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, BringWindowToTop, GetClassNameW, GetForegroundWindow, GetTopWindow,
    GetWindow, GetWindowLongW, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsIconic,
    IsWindow, IsWindowVisible, SetForegroundWindow, SetWindowPos, ShowWindowAsync,
    SwitchToThisWindow, ASFW_ANY, GWL_EXSTYLE, GWL_STYLE, GW_HWNDNEXT, HWND_TOP, HWND_TOPMOST,
    SWP_ASYNCWINDOWPOS, SWP_NOMOVE, SWP_NOSIZE, SW_RESTORE, SW_SHOW, SW_SHOWNORMAL, WS_CHILD,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
};

use crate::catalog::{self, AppEntry};
use crate::win32::{from_wide, wide};

const WATCH_TIMEOUT_MS: u64 = 2000;
const WATCH_POLL_MS: u64 = 35;
const EXISTING_FALLBACK_MS: u64 = 500;
const MIN_CANDIDATE_W: i32 = 80;
const MIN_CANDIDATE_H: i32 = 60;

static LAUNCH_SEQ: AtomicU64 = AtomicU64::new(0);
static APP_VISIBLE: AtomicBool = AtomicBool::new(false);

/// 记录启动台当前是否处于可见交互态，供后台启动置前观察线程及时让位。
pub fn set_app_visible(visible: bool) {
    APP_VISIBLE.store(visible, Ordering::SeqCst);
}

/// 递增启动序号，立即终止之前尚未结束的窗口置前观察任务。
pub fn bump_launch_seq() -> u64 {
    LAUNCH_SEQ.fetch_add(1, Ordering::SeqCst) + 1
}

/// 启动前可见顶层应用窗口快照，用于区分新创建窗口与已存在窗口。
#[derive(Clone, Debug)]
pub struct WindowSnapshot {
    pub hwnd: isize,
    pub pid: u32,
    pub exe_name: String,
    pub class_name: String,
    pub title: String,
    pub is_iconic: bool,
}

#[derive(Clone, Debug, Default)]
struct LaunchTargetHint {
    exe_names: Vec<String>,
    uwp_tokens: Vec<String>,
    display_name: String,
    allow_existing_fallback: bool,
}

struct OwnedProcess(HANDLE);

impl OwnedProcess {
    fn pid(&self) -> Option<u32> {
        if self.0.is_invalid() {
            return None;
        }
        let pid = unsafe { GetProcessId(self.0) };
        (pid != 0).then_some(pid)
    }

    fn has_exited(&self) -> bool {
        if self.0.is_invalid() {
            return true;
        }
        // WAIT_OBJECT_0 (0) 表示外部单实例启动器已投递完消息并退出
        unsafe { WaitForSingleObject(self.0, 0).0 == 0 }
    }
}

impl Drop for OwnedProcess {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// 在发起异步启动前捕获当前桌面 Z-order 顶层窗口快照（按从上到下排序）。
pub fn capture_window_snapshot(launcher_hwnd: HWND) -> Vec<WindowSnapshot> {
    collect_candidate_windows(launcher_hwnd)
}

#[allow(dead_code)]
pub fn launch_async(entry: AppEntry, on_result: impl FnOnce(Result<(), String>) + Send + 'static) {
    let seq = bump_launch_seq();
    let pre = capture_window_snapshot(HWND::default());
    launch_async_with_context(entry, seq, 0, pre, on_result);
}

/// 携带启动前快照与启动台窗口上下文异步拉起应用，并在需要时把目标窗口推至前台最上层。
pub fn launch_async_with_context(
    entry: AppEntry,
    seq: u64,
    launcher_hwnd: isize,
    pre_snapshot: Vec<WindowSnapshot>,
    on_result: impl FnOnce(Result<(), String>) + Send + 'static,
) {
    std::thread::spawn(move || {
        unsafe {
            let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
            let need_uninit = hr.is_ok();
            let hint = build_target_hint(&entry);
            let (res, proc_handle, uwp_pid) = launch_inner(&entry);
            let is_ok = res.is_ok();
            on_result(res);
            if is_ok {
                monitor_and_promote_launched_window(
                    seq,
                    HWND(launcher_hwnd as *mut _),
                    &pre_snapshot,
                    &hint,
                    proc_handle.as_ref(),
                    uwp_pid,
                );
            }
            drop(proc_handle);
            if need_uninit {
                CoUninitialize();
            }
        }
    });
}

#[allow(dead_code)]
pub fn launch(entry: &AppEntry) -> Result<(), String> {
    unsafe {
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        let need_uninit = hr.is_ok();
        let (r, _proc, _uwp_pid) = launch_inner(entry);
        if need_uninit {
            CoUninitialize();
        }
        r
    }
}

unsafe fn launch_inner(entry: &AppEntry) -> (Result<(), String>, Option<OwnedProcess>, Option<u32>) {
    let show = SW_SHOWNORMAL.0;
    let explicit_missing = !entry.target.is_empty()
        && !entry.target.starts_with("shell:")
        && !entry.target.contains('%')
        && (entry.target.contains('\\') || entry.target.contains('/'))
        && !Path::new(&entry.target).exists();
    // 主进程以管理员身份运行时，优先委托桌面 Explorer 以普通用户权限拉起存在的目标应用
    if !explicit_missing
        && crate::win32::is_process_elevated()
        && crate::win32::shell_execute_unelevated(
            &entry.target,
            (!entry.args.is_empty()).then_some(entry.args.as_str()),
            None,
            None,
            show,
        )
        .is_ok()
    {
        return (Ok(()), None, None);
    }
    let target = wide(&entry.target);
    let args = wide(&entry.args);
    let mut sei = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC | SEE_MASK_NO_CONSOLE | SEE_MASK_NOCLOSEPROCESS,
        lpFile: PCWSTR(target.as_ptr()),
        nShow: show,
        ..Default::default()
    };
    if !entry.args.is_empty() {
        sei.lpParameters = PCWSTR(args.as_ptr());
    }
    if ShellExecuteExW(&mut sei).is_ok() {
        let proc_handle = (!sei.hProcess.is_invalid()).then_some(OwnedProcess(sei.hProcess));
        if let Some(pid) = proc_handle.as_ref().and_then(|h| h.pid()) {
            let _ = AllowSetForegroundWindow(pid);
        }
        return (Ok(()), proc_handle, None);
    }
    // 打包应用：回退到激活管理器并显式向 COM 代理传递前台权限
    if let Some(aumid) = entry.target.strip_prefix("shell:AppsFolder\\") {
        if let Ok(mgr) = CoCreateInstance::<_, IApplicationActivationManager>(
            &ApplicationActivationManager,
            None,
            CLSCTX_INPROC_SERVER,
        ) {
            let _ = CoAllowSetForegroundWindow(&mgr, None);
            let a = wide(aumid);
            if let Ok(pid) = mgr.ActivateApplication(PCWSTR(a.as_ptr()), PCWSTR::null(), AO_NONE) {
                if pid != 0 {
                    let _ = AllowSetForegroundWindow(pid);
                }
                return (Ok(()), None, (pid != 0).then_some(pid));
            }
        }
    }
    let err = windows::Win32::Foundation::GetLastError().0;
    let msg = if err == 0 {
        "系统拒绝启动该程序".into()
    } else {
        crate::win32::error_text(err)
    };
    (Err(msg), None, None)
}

/// 跟踪拉起后的窗口：若新窗口或被唤醒的单实例窗口被原窗口遮挡，则主动将其提到前台最上层。
unsafe fn monitor_and_promote_launched_window(
    seq: u64,
    launcher_hwnd: HWND,
    pre_snapshot: &[WindowSnapshot],
    hint: &LaunchTargetHint,
    proc_handle: Option<&OwnedProcess>,
    uwp_pid: Option<u32>,
) {
    let launched_pid = proc_handle.and_then(|h| h.pid()).or(uwp_pid);
    let before_set: HashSet<isize> = pre_snapshot.iter().map(|w| w.hwnd).collect();
    let before_iconic: HashMap<isize, bool> = pre_snapshot.iter().map(|w| (w.hwnd, w.is_iconic)).collect();
    let mut fallback_fg: Option<isize> = None;
    let mut promoted_hwnd: Option<isize> = None;
    let mut saw_new_fg_at: Option<Instant> = None;
    let started = Instant::now();

    loop {
        if LAUNCH_SEQ.load(Ordering::SeqCst) != seq || APP_VISIBLE.load(Ordering::SeqCst) {
            return;
        }
        let elapsed = started.elapsed();
        if elapsed >= Duration::from_millis(WATCH_TIMEOUT_MS) {
            return;
        }

        let cur_fg = GetForegroundWindow();
        if !cur_fg.is_invalid() && cur_fg != launcher_hwnd {
            let cur_fg_id = cur_fg.0 as isize;
            if fallback_fg.is_none() && before_set.contains(&cur_fg_id) {
                fallback_fg = Some(cur_fg_id);
            }
            if promoted_hwnd == Some(cur_fg_id) {
                return;
            }
            // 用户在启动期间手动切去了另一个原本已存在的无关窗口，立即尊重用户操作并退出
            if before_set.contains(&cur_fg_id)
                && fallback_fg != Some(cur_fg_id)
                && !pre_snapshot
                    .iter()
                    .any(|w| w.hwnd == cur_fg_id && matches_target(w, hint, launched_pid))
            {
                return;
            }
            // 新打开的窗口已成功抢占前台（如正常情况或延迟启动完成）
            if !before_set.contains(&cur_fg_id) && is_foreground_candidate(cur_fg) {
                if let Some(snap) = snapshot_single_window(cur_fg) {
                    if matches_target(&snap, hint, launched_pid) {
                        return;
                    }
                }
                let first = *saw_new_fg_at.get_or_insert_with(Instant::now);
                if first.elapsed() >= Duration::from_millis(450) {
                    return;
                }
            }
        }

        let cur_windows = collect_candidate_windows(launcher_hwnd);

        // 优先识别启动后新出现的应用窗口（含启动器/UWP/子进程创建的真正主窗口）
        if let Some(new_w) = pick_new_candidate(&cur_windows, &before_set, hint, launched_pid) {
            if cur_fg.0 as isize == new_w.hwnd {
                if matches_target(new_w, hint, launched_pid) || elapsed >= Duration::from_millis(600) {
                    return;
                }
            } else if promoted_hwnd != Some(new_w.hwnd) {
                let _ = bring_window_to_foreground(HWND(new_w.hwnd as *mut _));
                promoted_hwnd = Some(new_w.hwnd);
                if GetForegroundWindow().0 as isize == new_w.hwnd {
                    return;
                }
            }
        } else if let Some(restored_w) = cur_windows.iter().find(|w| {
            before_iconic.get(&w.hwnd) == Some(&true)
                && !w.is_iconic
                && matches_target(w, hint, launched_pid)
        }) {
            // 已有最小化单实例窗口刚被唤醒还原但被其它窗口压住
            if cur_fg.0 as isize != restored_w.hwnd {
                let _ = bring_window_to_foreground(HWND(restored_w.hwnd as *mut _));
            }
            return;
        } else if hint.allow_existing_fallback
            && (elapsed >= Duration::from_millis(EXISTING_FALLBACK_MS)
                || proc_handle.is_some_and(|p| p.has_exited()))
        {
            // 若单实例应用本就运行在其它窗口下方（未创建新 HWND），且前台仍停留在旧窗口，则主动置前它
            let fg_stuck = cur_fg.is_invalid()
                || cur_fg == launcher_hwnd
                || fallback_fg == Some(cur_fg.0 as isize);
            if fg_stuck {
                if let Some(existing_w) = cur_windows
                    .iter()
                    .find(|w| before_set.contains(&w.hwnd) && matches_target(w, hint, launched_pid))
                {
                    if cur_fg.0 as isize != existing_w.hwnd {
                        let _ = bring_window_to_foreground(HWND(existing_w.hwnd as *mut _));
                    }
                    return;
                }
            }
        }

        std::thread::sleep(Duration::from_millis(WATCH_POLL_MS));
    }
}

fn pick_new_candidate<'a>(
    cur_windows: &'a [WindowSnapshot],
    before_set: &HashSet<isize>,
    hint: &LaunchTargetHint,
    launched_pid: Option<u32>,
) -> Option<&'a WindowSnapshot> {
    let mut any_new: Option<&WindowSnapshot> = None;
    for w in cur_windows {
        if before_set.contains(&w.hwnd) || w.is_iconic {
            continue;
        }
        if matches_target(w, hint, launched_pid) {
            return Some(w);
        }
        if any_new.is_none() {
            any_new = Some(w);
        }
    }
    any_new
}

/// 将目标窗口安全提至前台及 Z-order 顶端，保留其原有的 TOPMOST 状态，避免对无响应窗口死锁。
pub(crate) unsafe fn bring_window_to_foreground(hwnd: HWND) -> bool {
    if hwnd.is_invalid() || !IsWindow(hwnd).as_bool() {
        return false;
    }
    if IsIconic(hwnd).as_bool() {
        let _ = ShowWindowAsync(hwnd, SW_RESTORE);
        let target_tid = GetWindowThreadProcessId(hwnd, None);
        if target_tid != GetCurrentThreadId() {
            for _ in 0..8 {
                if !IsIconic(hwnd).as_bool() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    } else if !IsWindowVisible(hwnd).as_bool() {
        let _ = ShowWindowAsync(hwnd, SW_SHOW);
    }
    let _ = AllowSetForegroundWindow(ASFW_ANY);
    if SetForegroundWindow(hwnd).as_bool() && GetForegroundWindow() == hwnd {
        let _ = BringWindowToTop(hwnd);
        return true;
    }

    let cur_tid = GetCurrentThreadId();
    let fg = GetForegroundWindow();
    let fg_tid = if !fg.is_invalid() {
        GetWindowThreadProcessId(fg, None)
    } else {
        0
    };
    let target_tid = GetWindowThreadProcessId(hwnd, None);
    let attached_fg =
        fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(cur_tid, fg_tid, true).as_bool();
    let attached_target = target_tid != 0
        && target_tid != cur_tid
        && target_tid != fg_tid
        && AttachThreadInput(cur_tid, target_tid, true).as_bool();

    let _ = AllowSetForegroundWindow(ASFW_ANY);
    let _ = SetForegroundWindow(hwnd);
    let _ = BringWindowToTop(hwnd);
    // 保留窗口原有的 TOPMOST 属性；若跨进程仍未被系统提到前景，则通过短促 TOPMOST->NOTOPMOST 刷新非置顶 Z-order
    let is_topmost = (GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0) != 0;
    let async_flag = if target_tid != cur_tid {
        SWP_ASYNCWINDOWPOS
    } else {
        windows::Win32::UI::WindowsAndMessaging::SET_WINDOW_POS_FLAGS(0)
    };
    if is_topmost {
        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | async_flag,
        );
    } else {
        let _ = SetWindowPos(
            hwnd,
            HWND_TOP,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | async_flag,
        );
    }

    if attached_target {
        let _ = AttachThreadInput(cur_tid, target_tid, false);
    }
    if attached_fg {
        let _ = AttachThreadInput(cur_tid, fg_tid, false);
    }

    if GetForegroundWindow() == hwnd {
        return true;
    }

    SwitchToThisWindow(hwnd, true);
    if !is_topmost && GetForegroundWindow() != hwnd {
        // 系统仍拦截跨进程 HWND_TOP 时，借一次无激活置顶回落把目标抬到普通窗口最上层
        let noact = windows::Win32::UI::WindowsAndMessaging::SWP_NOACTIVATE;
        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | noact | async_flag,
        );
        let _ = SetWindowPos(
            hwnd,
            windows::Win32::UI::WindowsAndMessaging::HWND_NOTOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | noact | async_flag,
        );
    }
    GetForegroundWindow() == hwnd
}

fn is_ignored_shell_class(cls: &str) -> bool {
    matches!(
        cls,
        "Progman"
            | "WorkerW"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "NotifyIconOverflowWindow"
            | "TopLevelWindowForOverflowXamlIsland"
            | "IME"
            | "MSCTFIME UI"
            | "tooltips_class32"
            | "DummyDWMListenerWindow"
            | "ForegroundStaging"
            | "EdgeUiInputTopWndClass"
            | "NativeHWNDHost"
    )
}

unsafe fn is_foreground_candidate(hwnd: HWND) -> bool {
    if hwnd.is_invalid() || !IsWindow(hwnd).as_bool() || !IsWindowVisible(hwnd).as_bool() {
        return false;
    }
    let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
    let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
    if (style & WS_CHILD.0) != 0 || (ex_style & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0)) != 0 {
        return false;
    }
    let mut cloaked = 0u32;
    if DwmGetWindowAttribute(
        hwnd,
        DWMWA_CLOAKED,
        &mut cloaked as *mut u32 as *mut _,
        std::mem::size_of::<u32>() as u32,
    )
    .is_ok()
        && cloaked != 0
    {
        return false;
    }
    let cls = window_class_name(hwnd);
    if is_ignored_shell_class(&cls) {
        return false;
    }
    if !IsIconic(hwnd).as_bool() {
        let mut rc = RECT::default();
        if GetWindowRect(hwnd, &mut rc).is_err()
            || (rc.right - rc.left) < MIN_CANDIDATE_W
            || (rc.bottom - rc.top) < MIN_CANDIDATE_H
        {
            return false;
        }
    }
    true
}

unsafe fn snapshot_single_window(hwnd: HWND) -> Option<WindowSnapshot> {
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid == 0 || pid == std::process::id() {
        return None;
    }
    Some(WindowSnapshot {
        hwnd: hwnd.0 as isize,
        pid,
        exe_name: process_exe_name(pid),
        class_name: window_class_name(hwnd),
        title: window_title(hwnd),
        is_iconic: IsIconic(hwnd).as_bool(),
    })
}

pub(crate) fn collect_candidate_windows(launcher_hwnd: HWND) -> Vec<WindowSnapshot> {
    let mut out = Vec::new();
    let mut exe_cache: HashMap<u32, String> = HashMap::new();
    let self_pid = std::process::id();
    unsafe {
        let mut cur = GetTopWindow(None).unwrap_or_default();
        let mut steps = 0usize;
        while !cur.is_invalid() && steps < 2048 {
            steps += 1;
            if cur != launcher_hwnd && is_foreground_candidate(cur) {
                let mut pid = 0u32;
                GetWindowThreadProcessId(cur, Some(&mut pid));
                if pid != 0 && pid != self_pid {
                    let exe_name = exe_cache
                        .entry(pid)
                        .or_insert_with(|| process_exe_name(pid))
                        .clone();
                    out.push(WindowSnapshot {
                        hwnd: cur.0 as isize,
                        pid,
                        exe_name,
                        class_name: window_class_name(cur),
                        title: window_title(cur),
                        is_iconic: IsIconic(cur).as_bool(),
                    });
                }
            }
            cur = GetWindow(cur, GW_HWNDNEXT).unwrap_or_default();
        }
    }
    out
}

unsafe fn window_class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    let n = GetClassNameW(hwnd, &mut buf);
    if n <= 0 {
        String::new()
    } else {
        from_wide(&buf[..n as usize])
    }
}

unsafe fn window_title(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = GetWindowTextW(hwnd, &mut buf);
    if n <= 0 {
        String::new()
    } else {
        from_wide(&buf[..n as usize]).trim().to_lowercase()
    }
}

pub(crate) unsafe fn process_exe_name(pid: u32) -> String {
    let Ok(proc_h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
        return String::new();
    };
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let ok = QueryFullProcessImageNameW(
        proc_h,
        PROCESS_NAME_WIN32,
        windows::core::PWSTR(buf.as_mut_ptr()),
        &mut len,
    )
    .is_ok();
    let _ = CloseHandle(proc_h);
    if !ok || len == 0 {
        return String::new();
    }
    let full = from_wide(&buf[..len as usize]);
    Path::new(&full)
        .file_name()
        .map(|s| s.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

fn push_exe_candidate(raw: &str, out: &mut Vec<String>) {
    let trimmed = raw.trim().trim_matches('"');
    if trimmed.is_empty() {
        return;
    }
    let expanded = if trimmed.contains('%') {
        catalog::expand_env(trimmed)
    } else {
        trimmed.to_string()
    };
    let Some(name) = Path::new(&expanded)
        .file_name()
        .map(|s| s.to_string_lossy().to_lowercase())
    else {
        return;
    };
    if name.ends_with(".exe") && !out.contains(&name) {
        out.push(name);
    }
}

fn extract_process_start_exes(args: &str, out: &mut Vec<String>) {
    let lower = args.to_ascii_lowercase();
    let key = "--processstart";
    let Some(pos) = lower.find(key) else { return };
    let rest = args[pos + key.len()..].trim_start();
    let rest = rest.strip_prefix('=').unwrap_or(rest).trim_start();
    let token = if let Some(after_q) = rest.strip_prefix('"') {
        after_q.split('"').next().unwrap_or("")
    } else {
        rest.split_whitespace().next().unwrap_or("")
    };
    push_exe_candidate(token, out);
}

fn is_generic_wrapper_exe(name: &str) -> bool {
    matches!(
        name,
        "update.exe" | "cmd.exe" | "rundll32.exe" | "wscript.exe" | "cscript.exe"
    )
}

fn build_target_hint(entry: &AppEntry) -> LaunchTargetHint {
    let mut exe_names = Vec::new();
    let mut uwp_tokens = Vec::new();

    if let Some(aumid) = entry.target.strip_prefix("shell:AppsFolder\\") {
        let pkg = aumid.split('!').next().unwrap_or(aumid);
        let pkg_name = pkg.split('_').next().unwrap_or(pkg).to_lowercase();
        let app_id = aumid.split('!').nth(1).unwrap_or("").to_lowercase();
        for seg in pkg_name.split('.').chain(app_id.split('.')) {
            let clean = seg.trim();
            if clean.len() >= 3
                && !matches!(clean, "microsoft" | "windows" | "app" | "desktop" | "autogenerated")
                && !uwp_tokens.contains(&clean.to_string())
            {
                uwp_tokens.push(clean.to_string());
            }
        }
    } else {
        let target_exp = if entry.target.contains('%') {
            catalog::expand_env(&entry.target)
        } else {
            entry.target.clone()
        };
        if target_exp.to_lowercase().ends_with(".lnk") {
            if let Some(info) = catalog::read_lnk(Path::new(&target_exp)) {
                push_exe_candidate(&info.target, &mut exe_names);
                extract_process_start_exes(&info.args, &mut exe_names);
            }
        } else {
            push_exe_candidate(&target_exp, &mut exe_names);
        }
    }

    for alias in &entry.aliases {
        if alias.to_lowercase().ends_with(".exe") {
            push_exe_candidate(alias, &mut exe_names);
        }
    }
    extract_process_start_exes(&entry.args, &mut exe_names);

    // 仅把实际应用进程名作为已有窗口回退目标，排除 cmd/Update 等通用包装启动器
    if exe_names.iter().any(|n| !is_generic_wrapper_exe(n)) {
        exe_names.retain(|n| !is_generic_wrapper_exe(n));
    }
    let is_explorer_only = exe_names.len() == 1 && exe_names[0] == "explorer.exe";
    let allow_existing_fallback = !is_explorer_only
        && !(exe_names.len() == 1 && is_generic_wrapper_exe(&exe_names[0]));

    LaunchTargetHint {
        exe_names,
        uwp_tokens,
        display_name: entry.name.trim().to_lowercase(),
        allow_existing_fallback,
    }
}

fn matches_target(w: &WindowSnapshot, hint: &LaunchTargetHint, launched_pid: Option<u32>) -> bool {
    if launched_pid == Some(w.pid) {
        return true;
    }
    if w.exe_name == "explorer.exe" {
        return w.class_name == "CabinetWClass"
            && hint.exe_names.iter().any(|e| e == "explorer.exe");
    }
    if !w.exe_name.is_empty() && hint.exe_names.iter().any(|e| e == &w.exe_name) {
        return true;
    }
    let exe_stem = w.exe_name.strip_suffix(".exe").unwrap_or(&w.exe_name);
    if !hint.display_name.is_empty() && !w.title.is_empty() && w.title.contains(&hint.display_name)
    {
        return true;
    }
    if !hint.uwp_tokens.is_empty() {
        for tok in &hint.uwp_tokens {
            if exe_stem == tok
                || (exe_stem.len() >= 3 && exe_stem != "applicationframehost" && tok.contains(exe_stem))
                || (!w.title.is_empty() && w.title.contains(tok))
            {
                return true;
            }
        }
    }
    false
}

/// 确保窗口句柄参数存在（保留签名，供未来 Shell 需要父窗口时使用）。
#[allow(dead_code)]
fn _owner(_: HWND) {}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
    use windows::Win32::Graphics::Gdi::HBRUSH;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, FindWindowW, MSG, PM_REMOVE,
        PeekMessageW, RegisterClassExW, ShowWindow, TranslateMessage, DispatchMessageW,
        SW_MINIMIZE, SWP_NOACTIVATE, WINDOW_EX_STYLE, WNDCLASSEXW, WS_OVERLAPPEDWINDOW,
        WS_VISIBLE,
    };

    struct KillOnDrop(std::process::Child);
    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    unsafe extern "system" fn test_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }

    unsafe fn test_z_above(a: HWND, b: HWND) -> Option<bool> {
        let mut cur = GetTopWindow(None).unwrap_or_default();
        let mut steps = 0usize;
        while !cur.is_invalid() && steps < 2048 {
            steps += 1;
            if cur == a {
                return Some(true);
            }
            if cur == b {
                return Some(false);
            }
            cur = GetWindow(cur, GW_HWNDNEXT).unwrap_or_default();
        }
        None
    }

    unsafe fn create_test_window(cls: &str, title: &str, x: i32, y: i32) -> HWND {
        let hinst = crate::win32::hinstance();
        let wcls = wide(cls);
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(test_wnd_proc),
            hInstance: hinst,
            hbrBackground: HBRUSH(6usize as *mut _),
            lpszClassName: PCWSTR(wcls.as_ptr()),
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(wcls.as_ptr()),
            PCWSTR(wide(title).as_ptr()),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            x,
            y,
            320,
            240,
            None,
            None,
            hinst,
            None,
        )
        .unwrap()
    }

    unsafe fn pump_messages_for(dur: Duration) {
        let end = Instant::now() + dur;
        let mut msg = MSG::default();
        while Instant::now() < end {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn mk_entry(name: &str, target: &str, args: &str, aliases: Vec<&str>) -> AppEntry {
        AppEntry {
            id: "test".into(),
            name: name.into(),
            source: catalog::Source::Manual,
            target: target.into(),
            args: args.into(),
            aliases: aliases.into_iter().map(str::to_string).collect(),
            icon_key: String::new(),
            folder_id: String::new(),
            folder_name: String::new(),
        }
    }

    #[test]
    fn builds_target_hints_for_exe_squirrel_uwp_and_explorer() {
        let h_exe = build_target_hint(&mk_entry(
            "7-Zip",
            r"C:\Software\7-Zip\7zFM.exe",
            "",
            vec![],
        ));
        assert_eq!(h_exe.exe_names, vec!["7zfm.exe"]);
        assert!(h_exe.allow_existing_fallback);

        let h_squirrel = build_target_hint(&mk_entry(
            "Discord",
            r"C:\Users\Demo\AppData\Local\Discord\Update.exe",
            "--processStart Discord.exe",
            vec![],
        ));
        assert_eq!(h_squirrel.exe_names, vec!["discord.exe"]);
        assert!(h_squirrel.allow_existing_fallback);

        let h_uwp = build_target_hint(&mk_entry(
            "计算器",
            r"shell:AppsFolder\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App",
            "",
            vec![],
        ));
        assert!(h_uwp.uwp_tokens.contains(&"windowscalculator".to_string()));
        assert_eq!(h_uwp.display_name, "计算器");
        assert!(h_uwp.allow_existing_fallback);

        let h_exp = build_target_hint(&mk_entry("文件资源管理器", "explorer.exe", "", vec![]));
        assert!(!h_exp.allow_existing_fallback);
    }

    #[test]
    fn explorer_match_requires_cabinet_window_class() {
        let hint = build_target_hint(&mk_entry("文件资源管理器", "explorer.exe", "", vec![]));
        let progman = WindowSnapshot {
            hwnd: 1,
            pid: 100,
            exe_name: "explorer.exe".into(),
            class_name: "Progman".into(),
            title: "program manager".into(),
            is_iconic: false,
        };
        let cabinet = WindowSnapshot {
            hwnd: 2,
            pid: 100,
            exe_name: "explorer.exe".into(),
            class_name: "CabinetWClass".into(),
            title: "此电脑".into(),
            is_iconic: false,
        };
        assert!(!matches_target(&progman, &hint, None));
        assert!(matches_target(&cabinet, &hint, None));
    }

    #[test]
    fn uwp_and_exe_window_matching_works() {
        let h_uwp = build_target_hint(&mk_entry(
            "Claude",
            r"shell:AppsFolder\Claude_pzs8sxrjxfjjc!Claude",
            "",
            vec![],
        ));
        let uwp_win = WindowSnapshot {
            hwnd: 10,
            pid: 200,
            exe_name: "applicationframehost.exe".into(),
            class_name: "ApplicationFrameWindow".into(),
            title: "claude".into(),
            is_iconic: false,
        };
        assert!(matches_target(&uwp_win, &h_uwp, None));

        let h_lnk = build_target_hint(&mk_entry(
            "Chrome",
            r"C:\NonExist\Google Chrome.lnk",
            "",
            vec![r"C:\Program Files\Google\Chrome\Application\chrome.exe"],
        ));
        let chrome_win = WindowSnapshot {
            hwnd: 11,
            pid: 300,
            exe_name: "chrome.exe".into(),
            class_name: "Chrome_WidgetWin_1".into(),
            title: "new tab".into(),
            is_iconic: false,
        };
        assert!(matches_target(&chrome_win, &h_lnk, None));
    }

    #[test]
    fn pick_new_candidate_prefers_matching_non_iconic_new_window() {
        let hint = build_target_hint(&mk_entry(
            "Chrome",
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            "",
            vec![],
        ));
        let before: HashSet<isize> = [1].into_iter().collect();
        let windows = vec![
            WindowSnapshot {
                hwnd: 1,
                pid: 10,
                exe_name: "chrome.exe".into(),
                class_name: "Chrome_WidgetWin_1".into(),
                title: "old".into(),
                is_iconic: false,
            },
            WindowSnapshot {
                hwnd: 2,
                pid: 20,
                exe_name: "other.exe".into(),
                class_name: "Other".into(),
                title: "helper".into(),
                is_iconic: false,
            },
            WindowSnapshot {
                hwnd: 3,
                pid: 30,
                exe_name: "chrome.exe".into(),
                class_name: "Chrome_WidgetWin_1".into(),
                title: "minimized".into(),
                is_iconic: true,
            },
            WindowSnapshot {
                hwnd: 4,
                pid: 40,
                exe_name: "chrome.exe".into(),
                class_name: "Chrome_WidgetWin_1".into(),
                title: "new chrome".into(),
                is_iconic: false,
            },
        ];
        let picked = pick_new_candidate(&windows, &before, &hint, None).unwrap();
        assert_eq!(picked.hwnd, 4);
    }

    #[test]
    fn bring_window_to_foreground_raises_window_above_existing_in_z_order() {
        unsafe {
            let back = create_test_window("WinLaunchpadZOrderTest", "Back", 100, 100);
            let front = create_test_window("WinLaunchpadZOrderTest", "Front", 120, 120);

            assert_eq!(test_z_above(front, back), Some(true));
            let _ = bring_window_to_foreground(back);
            assert_eq!(test_z_above(back, front), Some(true));

            // 最小化状态下的窗口置前时应自动还原并回到上层
            let _ = ShowWindow(back, SW_MINIMIZE);
            assert!(IsIconic(back).as_bool());
            let _ = bring_window_to_foreground(back);
            let mut msg = MSG::default();
            for _ in 0..30 {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                if !IsIconic(back).as_bool() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            assert!(!IsIconic(back).as_bool());
            assert_eq!(test_z_above(back, front), Some(true));

            // 原先自带 TOPMOST 的窗口置前后不应丢失 WS_EX_TOPMOST 属性
            let _ = SetWindowPos(back, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
            let _ = bring_window_to_foreground(back);
            let ex = GetWindowLongW(back, GWL_EXSTYLE) as u32;
            assert_ne!(ex & WS_EX_TOPMOST.0, 0);

            let _ = DestroyWindow(front);
            let _ = DestroyWindow(back);
        }
    }

    #[test]
    fn e2e_helper_front() {
        if std::env::var("WINLAUNCHPAD_E2E_ROLE").as_deref() != Ok("front") {
            return;
        }
        unsafe {
            let hwnd = create_test_window("WinLaunchpadE2EFront", "E2EFront", 100, 100);
            pump_messages_for(Duration::from_secs(6));
            let _ = DestroyWindow(hwnd);
        }
    }

    #[test]
    fn e2e_helper_delayed_child() {
        if std::env::var("WINLAUNCHPAD_E2E_ROLE").as_deref() != Ok("child") {
            return;
        }
        std::thread::sleep(Duration::from_millis(120));
        unsafe {
            let hwnd = create_test_window("WinLaunchpadE2EChild", "E2EChild", 140, 140);
            // 故意把新窗口压在 Front 窗口下方，模拟未获前台授权时被其它窗口遮挡的场景
            if let Ok(front) = FindWindowW(PCWSTR(wide("WinLaunchpadE2EFront").as_ptr()), None) {
                if !front.is_invalid() {
                    let _ = SetWindowPos(
                        hwnd,
                        front,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                }
            }
            pump_messages_for(Duration::from_secs(4));
            let _ = DestroyWindow(hwnd);
        }
    }

    #[test]
    fn e2e_monitor_raises_delayed_child_window_above_existing() {
        let exe = std::env::current_exe().unwrap();
        let _front_guard = KillOnDrop(
            std::process::Command::new(&exe)
                .args(["launch::tests::e2e_helper_front", "--exact"])
                .env("WINLAUNCHPAD_E2E_ROLE", "front")
                .spawn()
                .unwrap(),
        );

        let front_cls = wide("WinLaunchpadE2EFront");
        let mut front_hwnd = HWND::default();
        for _ in 0..40 {
            if let Ok(h) = unsafe { FindWindowW(PCWSTR(front_cls.as_ptr()), None) } {
                if !h.is_invalid() {
                    front_hwnd = h;
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        assert!(!front_hwnd.is_invalid());

        let pre_snapshot = capture_window_snapshot(HWND::default());
        assert!(pre_snapshot.iter().any(|w| w.hwnd == front_hwnd.0 as isize));

        let seq = bump_launch_seq();
        set_app_visible(false);
        let child_proc = std::process::Command::new(&exe)
            .args(["launch::tests::e2e_helper_delayed_child", "--exact"])
            .env("WINLAUNCHPAD_E2E_ROLE", "child")
            .spawn()
            .unwrap();
        let child_pid = child_proc.id();
        let _child_guard = KillOnDrop(child_proc);
        let hint = LaunchTargetHint::default();

        unsafe {
            monitor_and_promote_launched_window(
                seq,
                HWND::default(),
                &pre_snapshot,
                &hint,
                None,
                Some(child_pid),
            );
        }

        let child_cls = wide("WinLaunchpadE2EChild");
        let child_hwnd = unsafe { FindWindowW(PCWSTR(child_cls.as_ptr()), None) }.unwrap_or_default();
        // 因为对跨进程窗口可能采用 SWP_ASYNCWINDOWPOS，给目标线程短暂时间完成消息队列处理
        let mut raised = None;
        for _ in 0..20 {
            if !child_hwnd.is_invalid() {
                raised = unsafe { test_z_above(child_hwnd, front_hwnd) };
                if raised == Some(true) {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(15));
        }

        assert!(!child_hwnd.is_invalid());
        assert_eq!(raised, Some(true));
    }
}
