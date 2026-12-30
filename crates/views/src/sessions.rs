//! Credential-free session summaries shared by the palette and welcome page.
use gpui::{App, IntoElement, ParentElement as _, Styled as _, div, prelude::FluentBuilder as _};
use gpui_kit::component::{ActiveTheme as _, h_flex};
use sessions::session::SessionEntry;
use ui::IconName;

/// Command palette search metadata (intentionally excludes connection credentials).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionSummary {
    pub id: u64,
    pub name: String,
    pub folder: Option<String>,
    pub user: String,
    pub host: String,
    pub port: u16,
    pub system: Option<String>,
}

impl SessionSummary {
    pub fn from_entries(entries: &[SessionEntry]) -> Vec<Self> {
        let mut out = Vec::new();
        Self::collect(entries, &mut Vec::new(), None, &mut out);
        out
    }

    /// IDs are unique and ordered by most recent use.
    pub fn recent(entries: &[SessionEntry], ids: &[u64]) -> Vec<Self> {
        let mut out = Vec::with_capacity(ids.len());
        Self::collect(entries, &mut Vec::new(), Some(ids), &mut out);
        out.sort_unstable_by_key(|r| ids.iter().position(|id| *id == r.id));
        out
    }

    fn collect<'a>(
        entries: &'a [SessionEntry],
        folders: &mut Vec<&'a str>,
        ids: Option<&[u64]>,
        out: &mut Vec<Self>,
    ) {
        for entry in entries {
            if ids.is_some_and(|ids| out.len() == ids.len()) {
                return;
            }
            match entry {
                SessionEntry::Folder(folder) => {
                    folders.push(&folder.name);
                    Self::collect(&folder.children, folders, ids, out);
                    folders.pop();
                }
                SessionEntry::Session(record) => {
                    if ids.is_some_and(|ids| !ids.contains(&record.id)) {
                        continue;
                    }
                    out.push(Self {
                        id: record.id,
                        name: record.name.clone(),
                        folder: (!folders.is_empty()).then(|| folders.join(" / ")),
                        user: record.user.clone(),
                        host: record.host.clone(),
                        port: record.port,
                        system: record.system.clone(),
                    });
                }
            }
        }
    }

    pub fn system_icon(&self) -> Option<ui::system_icons::SystemIcon> {
        self.system
            .as_deref()
            .and_then(ui::system_icons::SystemIcon::from_id)
    }

    pub fn endpoint(&self) -> String {
        if self.port == 22 {
            format!("{}@{}", self.user, self.host)
        } else {
            format!("{}@{}:{}", self.user, self.host, self.port)
        }
    }

    pub fn palette_row(&self, cx: &App) -> gpui::Div {
        let muted = cx.theme().muted_foreground;
        let endpoint = self.endpoint();
        let folder = self.folder.clone();
        h_flex()
            .w_full()
            .min_w_0()
            .items_center()
            .gap_2()
            .child(match self.system_icon() {
                Some(icon) => icon.element().into_any_element(),
                None => ui::ui_icon(IconName::Globe).into_any_element(),
            })
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_sm()
                            .child(self.name.clone()),
                    )
                    .when_some(folder, |row, folder| {
                        row.child(div().flex_none().text_xs().text_color(muted).child(folder))
                    }),
            )
            .child(
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(muted)
                    .child(endpoint),
            )
    }
}
