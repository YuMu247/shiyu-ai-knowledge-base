//! 字体加载:Inter(拉丁) + MiSans(中文) + JetBrains Mono(等宽) 内置打包,
//! 系统思源黑体/雅黑兜底;另注册 "bold" 家族(Inter SemiBold + MiSans Semibold),
//! egui 不合成加粗,标题类文本显式用 bold 家族。
use std::sync::Arc;

use egui::{FontData, FontDefinitions, FontFamily};

pub fn install_cjk(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();

    // 内置字体(编译期打包,跨机器一致)
    fonts.font_data.insert(
        "inter".to_owned(),
        Arc::new(FontData::from_static(include_bytes!("../assets/fonts/Inter-Regular.ttf"))),
    );
    fonts.font_data.insert(
        "inter_sb".to_owned(),
        Arc::new(FontData::from_static(include_bytes!("../assets/fonts/Inter-SemiBold.ttf"))),
    );
    fonts.font_data.insert(
        "jm".to_owned(),
        Arc::new(FontData::from_static(include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf"))),
    );
    fonts.font_data.insert(
        "misans".to_owned(),
        Arc::new(FontData::from_static(include_bytes!("../assets/fonts/MiSans-Regular.ttf"))),
    );
    fonts.font_data.insert(
        "misans_sb".to_owned(),
        Arc::new(FontData::from_static(include_bytes!("../assets/fonts/MiSans-Semibold.ttf"))),
    );

    // 系统 CJK 兜底(缺失字形时)
    for (name, path) in [
        ("noto-sc", r"C:\Windows\Fonts\NotoSansSC-VF.ttf"),
        ("msyh", r"C:\Windows\Fonts\msyh.ttc"),
        ("simhei", r"C:\Windows\Fonts\simhei.ttf"),
        ("deng", r"C:\Windows\Fonts\Deng.ttf"),
    ] {
        if let Ok(bytes) = std::fs::read(path) {
            fonts
                .font_data
                .insert(name.to_owned(), Arc::new(FontData::from_owned(bytes)));
            break;
        }
    }

    let fallback: Vec<String> = ["noto-sc", "msyh", "simhei", "deng"]
        .iter()
        .filter(|n| fonts.font_data.contains_key(**n))
        .map(|n| n.to_string())
        .collect();

    // egui 自带默认字体(含 emoji/图标字形)作为最后兜底,避免 ☰ ▢ 等字形变 "?"
    let mut defaults_prop: Vec<String> = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    let mut defaults_mono: Vec<String> = fonts
        .families
        .get(&FontFamily::Monospace)
        .cloned()
        .unwrap_or_default();

    // 拉丁用 Inter(排在 MiSans 前),中文走 MiSans,系统兜底在最后
    let mut prop = vec!["inter".to_owned(), "misans".to_owned()];
    prop.extend(fallback.clone());
    prop.append(&mut defaults_prop);
    fonts
        .families
        .insert(FontFamily::Proportional, prop);

    let mut mono = vec!["jm".to_owned(), "misans".to_owned()];
    mono.extend(fallback.clone());
    mono.append(&mut defaults_mono);
    fonts.families.insert(FontFamily::Monospace, mono);

    // bold 家族:标题/强调用(egui 不合成加粗)
    let mut bold = vec!["inter_sb".to_owned(), "misans_sb".to_owned()];
    bold.extend(fallback);
    let mut defaults_bold: Vec<String> = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    bold.append(&mut defaults_bold);
    fonts
        .families
        .insert(FontFamily::Name("bold".into()), bold);

    ctx.set_fonts(fonts);
}
