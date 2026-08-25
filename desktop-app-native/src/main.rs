// 拾语 原生壳入口：窗口 + CJK 字体 + 顶层 App。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod backend;
mod fonts;
mod http;
mod images;
mod single_instance;
mod state;
mod styles;
mod theme;
mod video_player;
mod workbench;

fn main() -> eframe::Result {
    // 崩溃取证：panic → 写 D:\VideoLens\panic.log（release 无控制台也能看到栈）
    std::panic::set_hook(Box::new(|info| {
        let payload = info.payload().downcast_ref::<&str>().copied().unwrap_or("?");
        let msg = format!("PANIC: {payload}\n{:?}", info);
        let _ = std::fs::write(r"D:\VideoLens\panic.log", &msg);
        eprintln!("{msg}");
    }));
    // 单实例：重复双击时唤起已运行窗口并退出，避免重复 spawn 后端。
    #[cfg(windows)]
    single_instance::ensure_single_instance();

    // 运行时窗口图标（任务栏/Alt-Tab 显示的是窗口图标而非 exe 资源图标，
    // 不显式设置时任务栏会一直用缓存的旧图标）。
    let icon = {
        use std::sync::Arc;
        let png: &[u8] = include_bytes!("../assets/icon_256.png");
        Arc::new(eframe::icon_data::from_png_bytes(png).expect("icon_256.png 解码失败"))
    };

    // 调试窗口尺寸（SHIYU_WINDOW="WxH"），默认 1366×860；供截图验证多尺寸。
    let inner = std::env::var("SHIYU_WINDOW")
        .ok()
        .and_then(|s| {
            let (a, b) = s.split_once('x')?;
            Some((a.parse().ok()?, b.parse().ok()?))
        })
        .unwrap_or((1366.0, 860.0));

    let mut options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([inner.0, inner.1])
            .with_min_inner_size([960.0, 640.0])
            .with_title("拾语")
            // 去掉系统标题栏，自绘一体化标题栏（☰ + 应用名 + 最小化/最大化/关闭）
            .with_decorations(false)
            .with_icon(icon),
        ..Default::default()
    };
    // 图形后端：默认 Glow(OpenGL) —— 本机 wgpu 初始化失败（GPU/驱动不稳）导致启动即 panic 101；
    // 需要时可用环境变量 SHIYU_RENDERER=wgpu 切回 wgpu 后端。
    options.renderer = if std::env::var("SHIYU_RENDERER").as_deref() == Ok("wgpu") {
        eframe::Renderer::Wgpu
    } else {
        eframe::Renderer::Glow
    };

    eframe::run_native(
        "shiyu",
        options,
        Box::new(|cc| {
            fonts::install_cjk(&cc.egui_ctx);
            theme::apply(&cc.egui_ctx);
            Ok(Box::new(app::VideoLensApp::new()))
        }),
    )
}
