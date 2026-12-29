//! 共享图标资产（SVG 操作图标、文件图标、系统图标）与基础 UI Chrome（状态栏、标签骨架）。

use std::collections::HashMap;
use std::sync::Arc;

use gpui::{
    AnyElement, App, AssetSource, DevicePixels, Global, ImageCacheError, Img, IntoElement,
    ObjectFit, ParsedSvg, Pixels, RenderImage, RenderOnce, Result, SharedString, Size, Styled as _,
    StyledImage as _, SvgRenderer, SvgSize, Window, img,
};
use gpui_kit::component::{Icon, IconNamed, icon_named};
use rust_embed::RustEmbed;

pub mod chrome;
pub mod commands;
pub mod dialog;
pub mod empty_state;
pub mod file_icons;
pub mod metrics;
pub mod progress;
pub mod system_icons;
pub mod toolbar;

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

#[derive(Default)]
struct ColoredSvgCache {
    parsed: HashMap<&'static str, Arc<ParsedSvg>>,
    rendered: HashMap<(&'static str, i32), Arc<RenderImage>>,
}

impl Global for ColoredSvgCache {}

fn device_icon_pixels(logical_px: f32, scale_factor: f32) -> i32 {
    (logical_px * scale_factor.max(1.0)).round().max(1.0) as i32
}

#[cfg(test)]
fn rasterize_colored_svg(
    renderer: &SvgRenderer,
    path: &'static str,
    device_px: i32,
) -> std::result::Result<Arc<RenderImage>, ImageCacheError> {
    let asset = Assets::get(path).ok_or_else(|| {
        ImageCacheError::Asset(format!("Embedded SVG asset not found: {path}").into())
    })?;
    let parsed = renderer.parse_svg(&asset.data)?;
    rasterize_parsed_svg(renderer, &parsed, device_px)
}

fn rasterize_parsed_svg(
    renderer: &SvgRenderer,
    parsed: &ParsedSvg,
    device_px: i32,
) -> std::result::Result<Arc<RenderImage>, ImageCacheError> {
    let size = Size::new(DevicePixels(device_px), DevicePixels(device_px));
    renderer
        .render_parsed(parsed, SvgSize::Size(size))
        .map_err(Into::into)
}

fn cached_colored_svg(
    path: &'static str,
    device_px: i32,
    cx: &mut App,
) -> std::result::Result<Arc<RenderImage>, ImageCacheError> {
    if !cx.has_global::<ColoredSvgCache>() {
        cx.set_global(ColoredSvgCache::default());
    }
    if let Some(image) = cx
        .global::<ColoredSvgCache>()
        .rendered
        .get(&(path, device_px))
        .cloned()
    {
        return Ok(image);
    }

    let renderer = cx.svg_renderer();
    let parsed = if let Some(parsed) = cx.global::<ColoredSvgCache>().parsed.get(path).cloned() {
        parsed
    } else {
        let asset = Assets::get(path).ok_or_else(|| {
            ImageCacheError::Asset(format!("Embedded SVG asset not found: {path}").into())
        })?;
        let parsed = Arc::new(renderer.parse_svg(&asset.data)?);
        cx.global_mut::<ColoredSvgCache>()
            .parsed
            .insert(path, parsed.clone());
        parsed
    };

    let image = rasterize_parsed_svg(&renderer, &parsed, device_px)?;
    cx.global_mut::<ColoredSvgCache>()
        .rendered
        .insert((path, device_px), image.clone());
    Ok(image)
}

fn colored_svg(path: &'static str, size: Pixels) -> Img {
    let logical_px = f32::from(size);
    img(move |window: &mut Window, cx: &mut App| {
        let device_px = device_icon_pixels(logical_px, window.scale_factor());
        Some(cached_colored_svg(path, device_px, cx))
    })
    .w(size)
    .h(size)
    .object_fit(ObjectFit::Contain)
    .flex_shrink_0()
}

/// File-manager-sized icon geometry, including slots resized by the UI toolkit.
pub fn ui_icon(icon: impl Into<Icon>) -> Icon {
    Icon::new(icon)
        .w(metrics::ICON_SIZE)
        .h(metrics::ICON_SIZE)
        .min_w(metrics::ICON_SIZE)
        .min_h(metrics::ICON_SIZE)
        .max_w(metrics::ICON_SIZE)
        .max_h(metrics::ICON_SIZE)
        .flex_shrink_0()
}

/// Shared full-color SVG presentation for file, terminal and host icons.
///
/// 按当前窗口实际设备像素尺寸（`16px * scale_factor`）1:1 光栅化并缓存，
/// 避免 1024×1024 大 viewBox SVG 经无 Mipmap 图集暴力缩小导致发虚。
pub fn colored_icon(path: &'static str) -> Img {
    colored_svg(path, metrics::ICON_SIZE)
}

/// 标题栏左上角使用的应用图标（保留原 SVG 渐变色彩并按目标设备像素精确光栅化）。
#[cfg(not(target_os = "macos"))]
pub fn app_icon(size: gpui::Pixels) -> Img {
    colored_svg("app-icon.svg", size)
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

    #[test]
    fn colored_svgs_rasterize_at_exact_target_device_pixels() {
        assert_eq!(device_icon_pixels(16.0, 1.0), 16);
        assert_eq!(device_icon_pixels(16.0, 1.25), 20);
        assert_eq!(device_icon_pixels(16.0, 1.5), 24);
        assert_eq!(device_icon_pixels(16.0, 2.0), 32);
        assert_eq!(device_icon_pixels(18.0, 1.25), 23);

        let renderer = gpui::SvgRenderer::new(std::sync::Arc::new(Assets));
        let ubuntu = rasterize_colored_svg(&renderer, "icons/systems/ubuntu.svg", 24).unwrap();
        assert_eq!(
            ubuntu.size(0),
            Size::new(DevicePixels(24), DevicePixels(24))
        );

        let app = rasterize_colored_svg(&renderer, "app-icon.svg", 27).unwrap();
        assert_eq!(app.size(0), Size::new(DevicePixels(27), DevicePixels(27)));
    }
}
