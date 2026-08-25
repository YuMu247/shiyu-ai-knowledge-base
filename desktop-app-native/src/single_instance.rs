//! 单实例守护：用命名互斥体防止重复启动（重复双击会 spawn 出第二个 backend.exe）。
//! 第二次启动时，找到已运行的窗口并唤起它，然后退出。

#![cfg(windows)]

use std::ptr;
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HWND, ERROR_ALREADY_EXISTS};
use windows_sys::Win32::System::Threading::{
    CreateMutexW, OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowW, GetWindowTextLengthW, GetWindowTextW, IsWindowVisible,
    GetWindowThreadProcessId, SetForegroundWindow, ShowWindow, SW_RESTORE,
};

fn win32_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 顶层窗口标题是否包含 keyword（大小写不敏感，兼容「拾语 · 就绪」等变体）。
unsafe fn window_title_contains(hwnd: HWND, keyword: &str) -> bool {
    let len = GetWindowTextLengthW(hwnd);
    if len <= 0 {
        return false;
    }
    let mut buf = vec![0u16; (len as usize) + 1];
    let n = GetWindowTextW(hwnd, buf.as_mut_ptr(), len + 1);
    if n <= 0 {
        return false;
    }
    let title = String::from_utf16_lossy(&buf[..n as usize]).to_lowercase();
    title.contains(&keyword.to_lowercase())
}

/// 该窗口是否属于当前 拾语.exe 进程，防止误把标题里含「拾语」的其它应用窗口（如 Codex/浏览器）当成自己。
unsafe fn window_belongs_to_current_exe(hwnd: HWND) -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let exe = exe.to_string_lossy().to_lowercase();

    let mut pid: u32 = 0;
    GetWindowThreadProcessId(hwnd, &mut pid);
    if pid == 0 {
        return false;
    }
    let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
    if handle.is_null() {
        return false;
    }
    let mut buf = [0u16; 1024];
    let mut size = (buf.len() as u32).min(32767);
    let ok = QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut size);
    CloseHandle(handle);
    if ok == 0 {
        return false;
    }
    String::from_utf16_lossy(&buf[..size as usize]).to_lowercase() == exe
}

/// 找到「拾语」实例窗口（精确标题优先，其次按标题包含 + 进程校验 → 唤起）。
unsafe fn find_shiyu_window() -> HWND {
    // 1) 精确标题
    let title = win32_wide("拾语");
    let hwnd = FindWindowW(ptr::null(), title.as_ptr());
    if !hwnd.is_null() && window_belongs_to_current_exe(hwnd) {
        return hwnd;
    }
    // 2) 枚举顶层可见窗口，标题包含「拾语」且确实属于本 exe
    let mut found: HWND = std::ptr::null_mut();
    let ctx = (&mut found as *mut HWND) as isize;
    extern "system" fn enum_cb(hwnd: HWND, lparam: isize) -> i32 {
        unsafe {
            if IsWindowVisible(hwnd) != 0
                && window_title_contains(hwnd, "拾语")
                && window_belongs_to_current_exe(hwnd)
            {
                *(lparam as *mut HWND) = hwnd;
                return 0;
            }
        }
        1
    }
    let _ = EnumWindows(Some(enum_cb), ctx);
    found
}

/// 若已有实例在运行，唤起其窗口并退出进程；否则持有互斥体继续运行。
pub fn ensure_single_instance() {
    let name = win32_wide("Shiyu_SingleInstance_Mutex");
    unsafe {
        let handle = CreateMutexW(ptr::null(), 0, name.as_ptr());
        if handle.is_null() {
            // 互斥体创建失败（极端情况）：不阻断启动
            return;
        }
        if GetLastError() == ERROR_ALREADY_EXISTS {
            // 可能场景 A：真·已有实例 → 唤起窗口后退出。
            // 可能场景 B：互斥体残留（上次进程崩溃/被杀，owner 已死，无活窗口）
            //             → 接管互斥体继续运行，禁止"找不到窗口就秒退"导致无法启动。
            let hwnd = find_shiyu_window();
            if !hwnd.is_null() {
                ShowWindow(hwnd, SW_RESTORE);
                SetForegroundWindow(hwnd);
                std::process::exit(0);
            }
            // 场景 B：无任何活窗口，接管继续运行（本进程成为新 owner）。
        }
        // 本进程持有互斥体直到退出：故意不调用 CloseHandle，进程结束时 OS 会自动释放。
        // handle 是原始指针（Copy），离开作用域不会关闭内核句柄，因此无需额外泄漏。
    }
}
