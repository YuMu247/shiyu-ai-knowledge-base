//! 单实例守护：用命名互斥体防止重复启动（重复双击会 spawn 出第二个 backend.exe）。
//! 第二次启动时，找到已运行的窗口并唤起它，然后退出。

#![cfg(windows)]

use std::ptr;
use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    FindWindowW, SetForegroundWindow, ShowWindow, SW_RESTORE,
};

fn win32_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 若已有实例在运行，唤起其窗口并退出进程；否则持有互斥体继续运行。
pub fn ensure_single_instance() {
    let name = win32_wide("Shiyu_SingleInstance_Mutex");
    unsafe {
        let handle = CreateMutexW(ptr::null(), 1, name.as_ptr());
        if handle.is_null() {
            // 互斥体创建失败（极端情况）：不阻断启动
            return;
        }
        if GetLastError() == ERROR_ALREADY_EXISTS {
            // 已有实例在运行：尝试唤起其窗口（best-effort，找不到就直接退出）
            let title = win32_wide("拾语");
            let hwnd = FindWindowW(ptr::null(), title.as_ptr());
            if !hwnd.is_null() {
                ShowWindow(hwnd, SW_RESTORE);
                SetForegroundWindow(hwnd);
            }
            std::process::exit(0);
        }
        // 本进程持有互斥体直到退出：故意不调用 CloseHandle，进程结束时 OS 会自动释放。
        // handle 是原始指针（Copy），离开作用域不会关闭内核句柄，因此无需额外泄漏。
    }
}
