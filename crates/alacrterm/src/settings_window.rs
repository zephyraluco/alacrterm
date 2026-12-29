//! 独立窗口形式的「设置」界面：主题 / 终端 / 更新，入口 [`AppRoot::open_settings_window`]。

use gpui::{
    AnyWindowHandle, App, AppContext as _, Bounds, Context, Entity, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, Subscription, WeakEntity, Window,
    WindowBounds, WindowKind, WindowOptions, div, px, size,
};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Root, Sizable as _, ThemeMode, TitleBar,
    button::Button,
    h_flex,
    select::{SearchableVec, Select, SelectEvent, SelectState},
    setting::{
        AnySettingField, NumberFieldOptions, SettingField, SettingGroup, SettingItem, SettingPage,
        Settings,
    },
    switch::Switch,
    v_flex,
};
use views::terminal::RenderSettings;

use crate::AppRoot;
use crate::app_config::{self, Preference};
use ui::IconName;

/// 初始尺寸（宽, 高）。
const WINDOW_SIZE: (f32, f32) = (760., 520.);
/// 最小尺寸（宽, 高）。
const MIN_WINDOW_SIZE: (f32, f32) = (560., 400.);

struct SettingsWindow {
    app_root: WeakEntity<AppRoot>,
    _main_window_closed: Subscription,
    _updates: Subscription,
    _settings: Subscription,
    font_picker: Entity<SelectState<SearchableVec<SharedString>>>,
    font_status: Option<SharedString>,
    fonts_ready: bool,
    _font_selection: Subscription,
    _font_scan: gpui::Task<()>,
}

impl SettingsWindow {
    /// 主窗口关闭即退出。
    fn new(
        main_window: AnyWindowHandle,
        app_root: WeakEntity<AppRoot>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let main_window_id = main_window.window_id();
        let font_picker = cx.new(|cx| {
            SelectState::new(
                SearchableVec::<SharedString>::new(Vec::new()),
                None,
                window,
                cx,
            )
            .searchable(true)
        });
        let font_selection = cx.subscribe_in(
            &font_picker,
            window,
            move |_, picker, event: &SelectEvent<SearchableVec<SharedString>>, window, cx| {
                if let SelectEvent::Confirm(Some(family)) = event {
                    Preference::FontFamily(family.clone()).save(cx);
                    let saved = app_config::settings(cx).render.font_family.clone();
                    if picker.read(cx).selected_value() != Some(&saved) {
                        picker.update(cx, |picker, cx| {
                            picker.set_selected_value(&saved, window, cx)
                        });
                    }
                }
            },
        );
        let font_scan = cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async { crate::system_fonts::scan() })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(families) => {
                        this.fonts_ready = !families.is_empty();
                        this.font_status = families.is_empty().then(|| "未发现系统等宽字体".into());
                        let current = app_config::settings(cx).render.font_family.clone();
                        this.font_picker.update(cx, |picker, cx| {
                            picker.set_items(
                                SearchableVec::new(
                                    families
                                        .into_iter()
                                        .map(SharedString::from)
                                        .collect::<Vec<_>>(),
                                ),
                                window,
                                cx,
                            );
                            picker.set_selected_value(&current, window, cx);
                        });
                    }
                    Err(error) => {
                        log::warn!("System font scan failed: {error}");
                        this.font_status = Some(error.into());
                    }
                }
                cx.notify();
            });
        });
        Self {
            font_picker,
            font_status: Some("正在扫描系统等宽字体…".into()),
            fonts_ready: false,
            _font_selection: font_selection,
            _font_scan: font_scan,
            app_root,
            _updates: cx.observe(&crate::updates::model(cx), |_, _, cx| cx.notify()),
            _settings: cx.observe_global_in::<app_config::Settings>(window, |this, window, cx| {
                let current = app_config::settings(cx).render.font_family.clone();
                if this.font_picker.read(cx).selected_value() != Some(&current) {
                    this.font_picker.update(cx, |picker, cx| {
                        picker.set_selected_value(&current, window, cx)
                    });
                }
                cx.notify();
            }),
            _main_window_closed: cx.on_window_closed(move |cx, closed| {
                if closed == main_window_id {
                    cx.quit();
                }
            }),
        }
    }

    fn font_field(&self) -> SettingField<SharedString> {
        let picker = self.font_picker.clone();
        let status = self.font_status.clone();
        let ready = self.fonts_ready;
        SettingField::render(move |options, _, cx| {
            v_flex()
                .gap_1()
                .w_full()
                .child(
                    Select::new(&picker)
                        .w_full()
                        .menu_max_h(px(280.))
                        .search_placeholder("搜索字体…")
                        .placeholder(app_config::settings(cx).render.font_family.clone())
                        .accessibility_label("终端字体")
                        .disabled(options.is_disabled() || !ready)
                        .with_size(options.size()),
                )
                .children(status.clone().map(|text| {
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(text)
                }))
                .into_any_element()
        })
    }

    /// 「主题」页。
    fn theme_page(&self, cx: &App) -> SettingPage {
        SettingPage::new("主题")
            .icon(ui::ui_icon(IconName::Moon))
            .group(
            SettingGroup::new()
                .item(
                    SettingItem::new("深色主题", theme_mode_switch())
                        .description("切换深色 / 浅色界面主题；终端配色在「终端」页单独选择。"),
                )
                .item(
                    SettingItem::new("深色模式配色", theme_dropdown(cx, ThemeMode::Dark))
                        .description("深色模式下用哪套主题；默认「跟随 gpui-kit」用内置配色。"),
                )
                .item(
                    SettingItem::new("浅色模式配色", theme_dropdown(cx, ThemeMode::Light))
                        .description(
                            "同上，作用于浅色模式。主题文件在 themes/global/ 下，改完即刻热重载。",
                        ),
                ),
        )
    }

    /// 「终端」页。
    fn terminal_page(&self, cx: &App) -> SettingPage {
        SettingPage::new("终端")
            .icon(ui::ui_icon(IconName::SquareTerminal))
            .default_open(true)
            .group(
                SettingGroup::new()
                    .item(render_item(
                        "终端配色",
                        "立即应用到所有终端并保存。默认／自定义使用 settings.json 的 terminal 子项中的颜色。",
                        terminal_color_dropdown(cx),
                    ))
                    .item(render_item(
                        "字体",
                        "终端字体族（系统里已安装的等宽字体）。",
                        self.font_field(),
                    ))
                    .item(render_item(
                        "字号",
                        "终端字体大小（逻辑像素），6 ~ 48。",
                        number_field(
                            settings::document::FONT_SIZE,
                            1.,
                            |render| render.font_size.as_f32(),
                            Preference::FontSize,
                        ),
                    ))
                    .item(render_item(
                        "字重",
                        "100 ~ 900，常用 400（常规）/ 700（粗体）。",
                        number_field(
                            settings::document::FONT_WEIGHT,
                            100.,
                            |render| render.font_weight.0,
                            Preference::FontWeight,
                        ),
                    ))
                    .item(render_item(
                        "行高倍数",
                        "行高 = 字号 × 该倍数，0.8 ~ 2.5（小于 1.0 会重叠）。",
                        number_field(
                            settings::document::LINE_HEIGHT,
                            0.05,
                            |render| render.line_height_multiplier,
                            Preference::LineHeight,
                        ),
                    ))
                    .item(render_item(
                        "最小对比度",
                        "APCA 最小对比度 Lc（0 = 关闭），0 ~ 106；过低的前景色会被抬亮。",
                        number_field(
                            settings::document::CONTRAST,
                            5.,
                            |render| render.minimum_contrast,
                            Preference::Contrast,
                        ),
                    ))
                    .item(render_item(
                        "光标形状",
                        "终端应用没有用 DECSCUSR 指定形状时用这个。",
                        SettingField::dropdown(
                            cursor_shape_options(),
                            |cx: &App| app_config::cursor_shape_name(app_config::settings(cx).render.cursor_shape).into(),
                            |value: SharedString, cx: &mut App| {
                                if let Some(shape) = app_config::parse_cursor_shape(&value) {
                                    Preference::CursorShape(shape).save(cx);
                                }
                            },
                        ),
                    ))
                    .item(render_item(
                        "光标闪烁",
                        "关闭后光标常亮（终端应用自己控制光标时不受影响）。",
                        SettingField::switch(
                            |cx: &App| app_config::settings(cx).render.cursor_blinks,
                            |value, cx| Preference::CursorBlinks(value).save(cx),
                        ),
                    )),
            )
            .group(suggestion_group())
    }
}

fn number_field(
    (min, max): (f64, f64),
    step: f64,
    read: fn(&RenderSettings) -> f32,
    edit: fn(f64) -> Preference,
) -> SettingField<f64> {
    SettingField::number_input(
        NumberFieldOptions { min, max, step },
        move |cx| app_config::as_number(read(&app_config::settings(cx).render)),
        move |value, cx| edit(value).save(cx),
    )
}

fn suggestion_group() -> SettingGroup {
    type Read = fn(&views::terminal::SuggestionSettings) -> bool;
    let fields: &[(&str, &str, Read, &str)] = &[
        (
            "命令建议",
            "显示终端补全候选列表。",
            |s| s.enabled,
            "enabled",
        ),
        (
            "自动显示建议",
            "关闭后使用 Ctrl+Space 手动查询。",
            |s| s.automatic,
            "automatic",
        ),
        (
            "历史候选",
            "仅保存当前分屏内存中的历史；关闭时清除。",
            |s| s.history,
            "history",
        ),
        (
            "Shell 命令候选",
            "使用当前 shell 的命令、别名和函数。",
            |s| s.commands,
            "commands",
        ),
        (
            "路径候选",
            "补全当前会话的文件和目录。",
            |s| s.paths,
            "paths",
        ),
        (
            "子命令和选项",
            "显示内置命令规格与说明。",
            |s| s.specifications,
            "specifications",
        ),
        (
            "项目参数",
            "从当前项目提供脚本和分支等候选。",
            |s| s.dynamic,
            "dynamic",
        ),
        (
            "模糊匹配",
            "命令名允许子序列匹配，前缀匹配优先。",
            |s| s.fuzzy,
            "fuzzy",
        ),
        (
            "接受后补空格",
            "文件和命令接受后追加空格；目录和历史除外。",
            |s| s.insert_trailing_space,
            "insert_trailing_space",
        ),
        (
            "SSH 自动集成",
            "为 Bash/Zsh 安装或复用启动入口，仅对 Alacrterm 会话启用。",
            |s| s.remote_integration,
            "remote_integration",
        ),
    ];
    let mut group = SettingGroup::new();
    for &(title, description, read, key) in fields {
        group = group.item(render_item(
            title,
            description,
            SettingField::switch(
                move |cx: &App| read(&app_config::settings(cx).render.suggestions),
                move |value, cx: &mut App| {
                    Preference::Suggestion(key, value).save(cx);
                },
            ),
        ));
    }
    group
}

/// 「深色主题」开关。
fn theme_mode_switch() -> SettingField<SharedString> {
    SettingField::render(move |options, _window, cx| {
        let dark = cx.theme().mode.is_dark();
        Switch::new(("theme-mode-switch", usize::from(dark)))
            .checked(dark)
            .disabled(options.is_disabled())
            .with_size(options.size())
            .on_click(move |next: &bool, _window, cx| {
                let mode = if *next {
                    ThemeMode::Dark
                } else {
                    ThemeMode::Light
                };
                Preference::ThemeMode(mode).save(cx);
                cx.refresh_windows();
            })
            .into_any_element()
    })
}

/// 主题下拉框：空串 = 跟随内置主题。
fn theme_dropdown(cx: &App, mode: ThemeMode) -> SettingField<SharedString> {
    SettingField::scrollable_dropdown(
        app_config::theme_options(cx, mode),
        move |cx: &App| {
            let settings = app_config::settings(cx);
            let name = if mode.is_dark() {
                &settings.dark_theme
            } else {
                &settings.light_theme
            };
            name.clone().unwrap_or_default()
        },
        move |value: SharedString, cx: &mut App| {
            let name = (!value.is_empty()).then_some(value);
            Preference::Theme(mode, name).save(cx);
        },
    )
}

fn terminal_color_dropdown(cx: &App) -> SettingField<SharedString> {
    let mut options = vec![(SharedString::default(), "默认／自定义".into())];
    let mut entries: Vec<_> = app_config::ColorSchemeRegistry::global(cx)
        .entries()
        .iter()
        .map(|(id, scheme)| {
            (
                SharedString::from(id.clone()),
                SharedString::from(scheme.name.clone()),
            )
        })
        .collect();
    entries.sort_by(|a, b| {
        a.1.to_lowercase()
            .cmp(&b.1.to_lowercase())
            .then(a.0.cmp(&b.0))
    });
    options.extend(entries);
    SettingField::scrollable_dropdown(
        options,
        |cx: &App| {
            app_config::settings(cx)
                .color_scheme
                .clone()
                .unwrap_or_default()
        },
        move |value: SharedString, cx: &mut App| {
            let id = (!value.is_empty()).then_some(value);
            Preference::ColorScheme(id).save(cx);
        },
    )
}

/// 渲染参数项：包一层 description。
fn render_item(
    title: &'static str,
    description: &'static str,
    field: impl AnySettingField + 'static,
) -> SettingItem {
    SettingItem::new(title, field).description(description)
}

fn cursor_shape_options() -> Vec<(SharedString, SharedString)> {
    [
        ("Block", "方块"),
        ("Underline", "下划线"),
        ("Bar", "竖线"),
        ("HollowBlock", "空心方块"),
        ("Hidden", "隐藏"),
    ]
    .into_iter()
    .map(|(value, label)| (value.into(), format!("{label}（{value}）").into()))
    .collect()
}

impl Render for SettingsWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .size_full()
            .bg(cx.theme().background)
            // 顶部：自绘标题栏。
            .child(
                TitleBar::new().child(
                    h_flex()
                        .w_full()
                        .px(px(8.))
                        .gap(px(8.))
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .overflow_hidden()
                                .text_size(px(13.))
                                .text_color(cx.theme().secondary_foreground)
                                .child("设置"),
                        ),
                ),
            )
            .child(
                div().flex_1().min_h_0().child(
                    Settings::new("app-settings")
                        .page(self.theme_page(cx))
                        .page(self.terminal_page(cx))
                        .page(update_page(self.app_root.clone(), cx)),
                ),
            )
        // 覆盖层由 gpui-kit `Root` 渲染。
    }
}

impl AppRoot {
    /// 打开或激活设置窗口。
    pub(crate) fn open_settings_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(handle) = self.settings_window
            && handle
                .update(cx, |_, window, _| window.activate_window())
                .is_ok()
        {
            return;
        }

        let main_window = window.window_handle();
        let bounds = Bounds::centered(None, size(px(WINDOW_SIZE.0), px(WINDOW_SIZE.1)), cx);
        let mut options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(MIN_WINDOW_SIZE.0), px(MIN_WINDOW_SIZE.1))),
            // 独立顶层窗口、不模态。
            kind: WindowKind::Normal,
            ..TitleBar::window_options()
        };
        // 任务栏 / Alt-Tab 里的窗口名。
        if let Some(titlebar) = options.titlebar.as_mut() {
            titlebar.title = Some("设置".into());
        }

        // 外层包一层 gpui-kit `Root`。
        let app_root = cx.entity().downgrade();
        let opening = cx.open_window(options, move |window, cx| {
            let view = cx.new(|cx| SettingsWindow::new(main_window, app_root, window, cx));
            cx.new(|cx| Root::new(view, window, cx))
        });
        cx.spawn(async move |this, cx| match opening.await {
            Ok(handle) => {
                let _ = this.update(cx, |this, cx| {
                    if this.closing {
                        let _ = handle.update(cx, |_, window, _| window.remove_window());
                    } else {
                        this.settings_window = Some(handle);
                    }
                });
            }
            Err(err) => log::error!("failed to open settings window: {err:#}"),
        })
        .detach();
    }
}

fn update_page(root: WeakEntity<AppRoot>, cx: &App) -> SettingPage {
    use crate::updates::{self, Phase};
    let model = updates::model(cx);
    let update = model.read(cx);
    let disabled = matches!(update.phase, Phase::Disabled);
    let version = SettingField::<SharedString>::render(|_, _, _| {
        div()
            .text_sm()
            .child(env!("CARGO_PKG_VERSION"))
            .into_any_element()
    });
    let automatic = SettingField::<SharedString>::render(move |options, _, cx| {
        let model = updates::model(cx);
        Switch::new("update-automatic")
            .checked(!disabled && model.read(cx).automatic)
            .disabled(disabled || options.is_disabled())
            .with_size(options.size())
            .on_click(move |enabled, _, cx| {
                model.update(cx, |update, cx| update.set_automatic(*enabled, cx))
            })
            .into_any_element()
    });
    let check = SettingField::<SharedString>::render(move |options, _, cx| {
        let model = updates::model(cx);
        let update = model.read(cx);
        let root = root.clone();
        Button::new("check-update")
            .label(if update.phase.has_update() {
                "查看更新"
            } else {
                "检查更新"
            })
            .with_size(options.size())
            .disabled(disabled || update.busy() || options.is_disabled())
            .on_click(move |_, window, cx| {
                crate::dialog::update::check(root.clone(), window, cx);
            })
            .into_any_element()
    });
    SettingPage::new("更新")
        .icon(ui::ui_icon(IconName::CircleArrowUp))
        .group(
            SettingGroup::new()
                .item(SettingItem::new("当前版本", version))
                .item(
                    SettingItem::new("自动检查更新", automatic)
                        .description("启动时检查是否有新版本。"),
                )
                .item(SettingItem::new("软件更新", check).description(update.status())),
        )
}
