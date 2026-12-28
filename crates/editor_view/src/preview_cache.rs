//! GPUI adapter for the process-local preview cache.
pub use foundation::file_cache::CacheLease;
use gpui::{App, Global};
use std::{ops::Deref, path::PathBuf};
pub struct PreviewCache(foundation::file_cache::FileCache);
impl Global for PreviewCache {}
impl PreviewCache {
    pub fn install(cx: &mut App) {
        cx.set_global(Self(foundation::file_cache::FileCache::new(&cache_root())));
    }
    pub fn global(cx: &App) -> &Self {
        cx.global::<Self>()
    }
}
impl Deref for PreviewCache {
    type Target = foundation::file_cache::FileCache;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
/// `<系统缓存>/alacrterm/preview`。
///
/// 用缓存目录而不是 `temp_dir()`：有些平台会在开窗口的当口清理临时目录，而缓存目录
/// 至少是有归属的。
fn cache_root() -> PathBuf {
    let base = dirs::cache_dir()
        .or_else(dirs::data_local_dir)
        .unwrap_or_else(std::env::temp_dir);
    base.join("alacrterm").join("preview")
}
