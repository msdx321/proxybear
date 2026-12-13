use std::rc::Rc;

use gpui::{prelude::*, *};
use gpui_base::SelectableText;
use gpui_component::{
    ActiveTheme, Disableable, Icon, IconName, Selectable, Sizable,
    button::{Button, ButtonGroup, ButtonVariants},
    h_flex,
    input::Input,
    v_flex,
};

use super::{SettingsView, group, page_header, row_with};
use crate::{config::LogLevel, settings::SettingsField};

/// Which recorded lines the viewer shows. Separate from the log level,
/// which decides what gets recorded.
#[derive(Clone, Copy, Default, Eq, PartialEq)]
pub(super) enum LineFilter {
    #[default]
    All,
    Warnings,
    Errors,
}

impl LineFilter {
    fn shows(self, line: &str) -> bool {
        // Lines without a level, such as continuations, are always shown.
        let less_severe: &[&str] = match self {
            Self::All => return true,
            Self::Warnings => &["INFO", "DEBUG", "TRACE"],
            Self::Errors => &["WARN", "INFO", "DEBUG", "TRACE"],
        };
        line_level(line).is_none_or(|level| !less_severe.contains(&level))
    }
}

/// The level column of a `tracing` line: `<timestamp> <LEVEL> <target>: ...`.
fn line_level(line: &str) -> Option<&str> {
    line.split_whitespace().nth(1)
}

pub(super) struct LogList {
    state: ListState,
    window_width: Pixels,
    newest_id: Option<usize>,
    lines: Rc<Vec<(usize, SharedString)>>,
    copied: bool,
}

impl Default for LogList {
    fn default() -> Self {
        Self {
            state: ListState::new(0, ListAlignment::Top, px(32.)),
            window_width: px(0.),
            newest_id: None,
            lines: Rc::default(),
            copied: false,
        }
    }
}

impl LogList {
    fn entries(&self, empty: &'static str, cx: &App) -> AnyElement {
        if self.lines.is_empty() {
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .text_color(cx.theme().muted_foreground)
                .child(empty)
                .into_any_element();
        }

        let lines = self.lines.clone();
        list(self.state.clone(), move |index, _, cx| {
            let (id, line) = &lines[index];
            let color = match line_level(line) {
                Some("ERROR") => cx.theme().danger,
                Some("WARN") => cx.theme().warning,
                _ => cx.theme().foreground,
            };
            div()
                .id(("log-entry", *id))
                .px_3()
                .py_1p5()
                .when(index > 0, |row| {
                    row.border_t_1().border_color(cx.theme().border)
                })
                .text_color(color)
                .child(SelectableText::new("text", line.clone()))
                .into_any_element()
        })
        .size_full()
        .into_any_element()
    }
}

impl SettingsView {
    fn refresh_log_list(&mut self, cx: &App) {
        let lines = self.app.read(cx).log_tail.lines();
        let list = &mut self.log_list;
        let newest_id = lines.back().map(|(id, _)| *id);
        if newest_id == list.newest_id {
            return;
        }

        let query = self.log_query.read(cx).value().trim().to_lowercase();
        let visible: Vec<_> = lines
            .iter()
            .rev()
            .filter(|(_, line)| {
                self.log_filter.shows(line)
                    && (query.is_empty() || line.to_lowercase().contains(&query))
            })
            .cloned()
            .collect();

        // Follow the newest entry at the top, but keep a scrolled reader on
        // the same line as new entries arrive and older ones expire.
        let top = list.state.logical_scroll_top();
        list.state.reset(visible.len());
        if (top.item_ix > 0 || top.offset_in_item > px(0.))
            && let Some((anchor, _)) = list.lines.get(top.item_ix)
        {
            match visible.binary_search_by(|(id, _)| anchor.cmp(id)) {
                Ok(item_ix) => list.state.scroll_to(ListOffset { item_ix, ..top }),
                Err(_) => list.state.scroll_to_end(),
            }
        }
        list.newest_id = newest_id;
        list.lines = Rc::new(visible);
        list.copied = false;
    }

    fn copy_log_lines(&mut self, cx: &mut Context<Self>) {
        let lines = &self.log_list.lines;
        let text: Vec<&str> = lines.iter().rev().map(|(_, line)| line.as_ref()).collect();
        cx.write_to_clipboard(ClipboardItem::new_string(text.join("\n")));
        self.log_list.copied = true;
    }

    pub(super) fn logs(&mut self, window: &Window, cx: &mut App) -> impl IntoElement {
        let previous = self.log_list.newest_id;
        self.refresh_log_list(cx);
        let width = window.viewport_size().width;
        if previous != self.log_list.newest_id || width != self.log_list.window_width {
            // GPUI clears height hints on first layout and resize. Seed offscreen rows
            // afterwards so a fast scroll can reach beyond the measured rows.
            self.log_list.window_width = width;
            let state = self.log_list.state.clone();
            cx.defer(move |_| {
                state.with_uniform_item_height(px(32.));
            });
        }
        let app = self.app.read(cx);
        let logs = &app.log_tail;
        let log_level = app.config().log_level;
        let error = logs
            .error()
            .map(str::to_owned)
            .or_else(|| app.stats_snapshot.last_error.clone());
        let shown = self.log_list.lines.len();
        let count = logs.lines().len();
        let status = if count == 0 {
            logs.status().to_owned()
        } else if count == shown {
            format!(
                "{} · {count} {} · Newest first",
                logs.status(),
                if count == 1 { "line" } else { "lines" }
            )
        } else {
            format!(
                "{} · {shown} of {count} shown · Newest first",
                logs.status()
            )
        };
        let log_focus = self.log_focus.clone();
        let empty = if logs.lines().is_empty() {
            "No log entries yet at the selected level."
        } else {
            "No entries match."
        };
        let levels = ButtonGroup::new("log-level").children(
            [
                (LogLevel::Error, "Error"),
                (LogLevel::Warn, "Warn"),
                (LogLevel::Info, "Info"),
                (LogLevel::Debug, "Debug"),
                (LogLevel::Trace, "Trace"),
            ]
            .into_iter()
            .map(|(level, label)| {
                self.choice_button(
                    label,
                    label,
                    SettingsField::LogLevel(level),
                    log_level == level,
                )
            }),
        );
        let filters = ButtonGroup::new("line-filter").children(
            [
                ("show-all", "All", LineFilter::All),
                ("show-warnings", "Warnings", LineFilter::Warnings),
                ("show-errors", "Errors", LineFilter::Errors),
            ]
            .into_iter()
            .map(|(id, label, filter)| {
                let active = self.log_filter == filter;
                Button::new(id)
                    .label(label)
                    .small()
                    .selected(active)
                    .when(active, |button| button.primary())
                    .on_click(self.on_view(move |view, _| {
                        view.log_filter = filter;
                        view.log_list = LogList::default();
                    }))
            }),
        );
        let action = |id, icon, tooltip, field| {
            Button::new(id)
                .icon(icon)
                .small()
                .ghost()
                .tooltip(tooltip)
                .on_click(self.on_field(field))
        };

        v_flex()
            .size_full()
            .p_6()
            .gap_4()
            .child(
                h_flex().justify_between().child(page_header("Logs")).child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(status),
                ),
            )
            .child(group(
                None,
                [row_with("Log level", "Applies to new entries.", levels, cx)],
                cx,
            ))
            .when_some(app.feedback.clone(), |view, feedback| {
                view.child(div().text_sm().child(feedback))
            })
            .when_some(error, |view, error| {
                view.child(div().text_sm().text_color(cx.theme().danger).child(error))
            })
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div().flex_1().min_w_0().child(
                                    Input::new(&self.log_query)
                                        .small()
                                        .prefix(Icon::new(IconName::Search).small())
                                        .cleanable(true),
                                ),
                            )
                            .child(filters),
                    )
                    .child(
                        div()
                            .id("logs-scroll")
                            .track_focus(&self.log_focus)
                            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                                log_focus.focus(window, cx);
                            })
                            .cursor_text()
                            .overflow_hidden()
                            .flex_1()
                            .min_h_0()
                            .rounded_lg()
                            .border_1()
                            .border_color(cx.theme().border)
                            .bg(cx.theme().secondary)
                            .font_family("Menlo")
                            .text_xs()
                            .child(self.log_list.entries(empty, cx)),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(11.))
                                    .text_color(cx.theme().muted_foreground)
                                    .child(logs.path_label().to_owned()),
                            )
                            .when(self.log_list.copied, |bar| {
                                bar.child(
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().success)
                                        .child("Copied"),
                                )
                            })
                            .child(
                                Button::new("copy-log")
                                    .icon(IconName::Copy)
                                    .small()
                                    .ghost()
                                    .disabled(shown == 0)
                                    .tooltip("Copy shown lines, oldest first")
                                    .on_click(self.on_view(Self::copy_log_lines)),
                            )
                            .child(action(
                                "open-log",
                                IconName::ExternalLink,
                                "Open log file",
                                SettingsField::OpenLog,
                            ))
                            .child(action(
                                "reveal-log",
                                IconName::FolderOpen,
                                "Show in Finder",
                                SettingsField::RevealLog,
                            ))
                            .child(
                                action(
                                    "clear-log",
                                    IconName::Delete,
                                    "Clear log",
                                    SettingsField::ClearLog,
                                )
                                .danger(),
                            ),
                    ),
            )
    }
}
