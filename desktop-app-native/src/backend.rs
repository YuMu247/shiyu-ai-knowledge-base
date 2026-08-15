//! 后端进程管理：spawn backend.exe（动态端口）+ 退出时杀进程树。
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub struct Backend {
    pub port: u16,
    child: Child,
}

impl Backend {
    pub fn spawn() -> Result<Self, String> {
        let exe = locate_backend()?;
        let port = free_port();

        let mut cmd = Command::new(&exe);
        cmd.env("PORT", port.to_string());
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        let child = cmd
            .spawn()
            .map_err(|e| format!("无法启动后端 {}: {e}", exe.display()))?;

        Ok(Backend { port, child })
    }

    pub fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// 绑定 127.0.0.1:0 取一个空闲端口（绑定后立即释放，交给后端复用）。
fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .unwrap_or(8000)
}

/// 依次查找：环境变量覆盖 → 打包版子目录 → 打包版同级 → 开发仓库布局。
fn locate_backend() -> Result<PathBuf, String> {
    if let Ok(p) = std::env::var("VIDEOLENS_BACKEND") {
        if Path::new(&p).exists() {
            return Ok(p.into());
        }
    }

    let exe_dir = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_default();

    let candidates = [
        exe_dir.join("backend").join("backend.exe"),
        exe_dir.join("backend.exe"),
        // 开发仓库布局：…/desktop-app-native/target/{debug,release} → …/web-transcriber/packaging/dist/backend
        exe_dir
            .join("../../..")
            .join("packaging")
            .join("dist")
            .join("backend")
            .join("backend.exe"),
    ];

    for c in &candidates {
        if c.exists() {
            return Ok(c.clone());
        }
    }

    Err("未找到 backend.exe（可设置环境变量 VIDEOLENS_BACKEND 指向它）".into())
}
