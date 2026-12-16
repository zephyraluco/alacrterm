//! 共享图标资产（SVG 操作图标、文件图标、系统图标）与基础 UI Chrome（状态栏、标签骨架）。

use gpui::{
    AnyElement, App, AssetSource, Img, IntoElement, RenderOnce, Result, SharedString, Styled as _,
    Window, img, px,
};
use gpui_kit::component::{Icon, IconNamed, icon_named};
use rust_embed::RustEmbed;

pub mod chrome;
pub mod file_icons;
pub mod system_icons;

icon_named!(IconName, "../../assets/icons");

impl From<IconName> for AnyElement {
    fn from(value: IconName) -> Self {
        ui_icon(value).into_any_element()
    }
}

impl RenderOnce for IconName {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        ui_icon(self)
    }
}

/// File-manager-sized icon geometry, including slots resized by the UI toolkit.
pub fn ui_icon(icon: impl Into<Icon>) -> Icon {
    Icon::new(icon)
        .w(px(16.))
        .h(px(16.))
        .min_w(px(16.))
        .min_h(px(16.))
        .max_w(px(16.))
        .max_h(px(16.))
        .flex_shrink_0()
}

/// Shared full-color SVG presentation for file, terminal and host icons.
pub fn colored_icon(path: &'static str) -> Img {
    img(SharedString::from(path))
        .w(px(16.))
        .h(px(16.))
        .flex_shrink_0()
}

/// 标题栏左上角使用的应用图标（保留原 SVG 渐变色彩）。
#[cfg(not(target_os = "macos"))]
pub fn app_icon(size: gpui::Pixels) -> Img {
    img(SharedString::from("app-icon.svg"))
        .w(size)
        .h(size)
        .flex_shrink_0()
}

/// gpui 资产源：嵌入操作图标与 Material Icon Theme 的文件图标。
#[derive(RustEmbed)]
#[folder = "../../assets"]
#[include = "icons/**/*"]
#[include = "app-icon.svg"]
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<std::borrow::Cow<'static, [u8]>>> {
        Ok(Self::get(path).map(|f| f.data))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(Self::iter()
            .filter_map(|p| {
                if p.starts_with(path) {
                    Some(p.into())
                } else {
                    None
                }
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn svg_assets_use_material_style_roots_and_remain_valid() {
        let renderer = gpui::SvgRenderer::new(std::sync::Arc::new(Assets));
        for path in Assets::iter().filter(|path| path.ends_with(".svg")) {
            let asset = Assets::get(&path).unwrap();
            let source = std::str::from_utf8(&asset.data).unwrap();
            assert!(source.starts_with("<svg "), "{path}");
            let root = source.split_once('>').unwrap().0;
            assert!(root.contains("viewBox="), "{path}");
            assert!(
                !root.contains(" width=") && !root.contains(" height="),
                "{path}"
            );
            renderer
                .parse_svg(&asset.data)
                .unwrap_or_else(|error| panic!("{path}: {error}"));
        }
    }
}
