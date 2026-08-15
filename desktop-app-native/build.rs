// 嵌入 Windows 资源：图标 + 版本信息（供资源管理器显示，P5 打包打磨）。
fn main() {
    #[cfg(windows)]
    {
        let mut res = winres::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        res.set("FileDescription", "拾语 视频转文字");
        res.set("ProductName", "拾语");
        res.set("OriginalFilename", "拾语.exe");
        res.set("LegalCopyright", "拾语");
        res.set_version_info(winres::VersionInfo::PRODUCTVERSION, 0x0001_0000_0000_0000);
        if let Err(e) = res.compile() {
            eprintln!("winres: {e}");
        }
    }
}
