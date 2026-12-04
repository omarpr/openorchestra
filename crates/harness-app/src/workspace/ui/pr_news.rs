//! The PR news chip on a task member's sidebar row and the card it opens:
//! what is new on the member's pull request, **Send to agent** and
//! **Dismiss**.

use super::super::*;
use crate::workspace::pr_watch::{self as watch, PrNews};

/// The card's headline lines: the chip's label, one fact per line.
fn label_lines(news: &PrNews) -> Vec<String> {
    watch::news_label(news)
        .map(|label| label.split(" · ").map(str::to_string).collect())
        .unwrap_or_default()
}

/// Up to `max` comments as `(@author, first line of the body)`, and how
/// many more there are.
fn comment_lines(news: &PrNews, max: usize) -> (Vec<(String, String)>, usize) {
    let shown = news
        .comments
        .iter()
        .take(max)
        .map(|c| {
            let first = c
                .body
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .unwrap_or_default();
            (format!("@{}", c.author), first.to_string())
        })
        .collect();
    (shown, news.comments.len().saturating_sub(max))
}

impl HarnessWorkspace {
    /// The chip on a task member's row (a single-repo task's second line or
    /// a multi-repo task's repo row) while its PR has news: accent for
    /// comments, red once CI failed or the PR conflicts. A click selects the
    /// member and opens the card under the chip.
    pub(crate) fn pr_news_chip(
        &self,
        hx: &HarnessTheme,
        task_id: &str,
        worktree_id: &str,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        // The watcher's state is keyed by the task's slug, which a legacy
        // task's id is not.
        let news = self.pr_news_of_task(task_id, worktree_id)?;
        let label = watch::news_label(news)?;
        let color = if news.ci_failed_head.is_some() || news.conflict_base.is_some() {
            hx.red
        } else {
            hx.accent
        };
        let open = self
            .pr_news_card
            .as_ref()
            .is_some_and(|(t, w)| t == task_id && w == worktree_id);
        let (tid, wid) = (task_id.to_string(), worktree_id.to_string());
        Some(
            sidebar_chip(hx, color)
                .id(gpui::SharedString::from(format!("pr-news-{task_id}-{worktree_id}")))
                .relative()
                // A long label ends in an ellipsis; the tooltip has it
                // whole.
                .flex_shrink_1()
                .min_w_0()
                // Capped, so a multi-repo row's repo name (which grows from
                // nothing) keeps the rest of the row.
                .max_w(gpui::relative(0.45))
                .cursor_pointer()
                .hover(move |d| d.bg(tint(color, 0.25)))
                .tooltip(tip(label.clone()))
                .on_click(cx.listener(move |ws, _, window, cx| {
                    cx.stop_propagation();
                    ws.select(
                        Selection::Task {
                            task_id: tid.clone(),
                            member_id: Some(wid.clone()),
                        },
                        window,
                        cx,
                    );
                    ws.pr_news_card = Some((tid.clone(), wid.clone()));
                    cx.notify();
                }))
                .child(div().min_w_0().truncate().child(label))
                .when(open, |d| {
                    d.child(
                        div().absolute().top_full().left_0().mt_1().child(gpui::deferred(
                            gpui::anchored()
                                .anchor(gpui::Anchor::TopLeft)
                                .snap_to_window()
                                .child(self.render_pr_news_card(hx, task_id, worktree_id, news, cx)),
                        )),
                    )
                })
                .into_any_element(),
        )
    }

    /// What is new on the member's PR, **Send to agent** (off, saying why,
    /// when no agent of the member's is running) and **Dismiss**. A press
    /// outside closes it; the chip stays.
    fn render_pr_news_card(
        &self,
        hx: &HarnessTheme,
        task_id: &str,
        worktree_id: &str,
        news: &PrNews,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let target = self.send_target(task_id, worktree_id);
        let sending = self.pr_news_sending(task_id, worktree_id);
        let (shown, more) = comment_lines(news, 3);
        let why_off = target.err();
        let send_on = why_off.is_none() && !sending;

        let send_label = if sending { "Sending…" } else { "Send to agent" };
        let send = div()
            .id("pr-news-send")
            .flex_none()
            .px_2()
            .py(px(2.0))
            .rounded_md()
            .border_1()
            .text_xs()
            .role(gpui::Role::Button)
            .aria_label(send_label)
            .when(send_on, |d| {
                let (tid, wid) = (task_id.to_string(), worktree_id.to_string());
                d.border_color(hx.accent)
                    .bg(tint(hx.accent, 0.16))
                    .text_color(hx.accent)
                    .cursor_pointer()
                    .hover(|d| d.bg(tint(hx.accent, 0.28)))
                    .on_click(cx.listener(move |ws, _, window, cx| {
                        cx.stop_propagation();
                        ws.send_pr_news(&tid, &wid, window, cx);
                    }))
            })
            // Off: no click handler at all, and the reason as its tooltip.
            .when(!send_on, |d| {
                d.border_color(hx.border2)
                    .bg(hx.surface)
                    .text_color(hx.tx2)
                    .when_some(why_off, |d, why| d.tooltip(tip(why)))
            })
            .child(send_label);
        let dismiss = {
            let (tid, wid) = (task_id.to_string(), worktree_id.to_string());
            div()
                .id("pr-news-dismiss")
                .flex_none()
                .px_2()
                .py(px(2.0))
                .rounded_md()
                .border_1()
                .border_color(hx.border2)
                .bg(hx.surface)
                .text_xs()
                .text_color(hx.tx1)
                .role(gpui::Role::Button)
                .aria_label("Dismiss")
                .cursor_pointer()
                .hover(|d| d.bg(hx.surface_hover).text_color(hx.tx0))
                .tooltip(tip("Mark this as seen without sending it"))
                .on_click(cx.listener(move |ws, _, _, cx| {
                    cx.stop_propagation();
                    let slug = ws.task_slug(&tid);
                    ws.dismiss_pr_news(&slug, &wid, cx);
                }))
                .child("Dismiss")
        };
        let pr_url = news.pr_url.clone();

        div()
            .id("pr-news-card")
            .occlude()
            // Drawn inside the chip: undo its mono, tight, one-line text.
            .font_family(hx.font_ui)
            .line_height(gpui::phi())
            .whitespace_normal()
            .w(px(260.0))
            .p_2()
            .flex()
            .flex_col()
            .gap_1p5()
            .rounded_md()
            .bg(hx.surface2)
            .border_1()
            .border_color(hx.border2)
            .shadow_lg()
            .on_mouse_down_out(cx.listener(|ws, _, _, cx| {
                if ws.pr_news_card.take().is_some() {
                    cx.notify();
                }
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(hx.tx2)
                            .child("Pull request"),
                    )
                    .when(!pr_url.is_empty(), |d| {
                        d.child(
                            div()
                                .id("pr-news-open")
                                .text_xs()
                                .text_color(hx.tx1)
                                .cursor_pointer()
                                .hover(|d| d.text_color(hx.tx0))
                                .tooltip(tip("Open the pull request"))
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    cx.open_url(&pr_url);
                                })
                                .child("Open"),
                        )
                    }),
            )
            .children(label_lines(news).into_iter().map(|line| {
                div().text_sm().text_color(hx.tx0).child(line)
            }))
            .children(shown.into_iter().map(|(who, first)| {
                div()
                    .flex()
                    .gap_1()
                    .min_w_0()
                    .text_xs()
                    .child(div().flex_none().text_color(hx.tx1).child(who))
                    .child(div().min_w_0().truncate().text_color(hx.tx2).child(first))
            }))
            .when(more > 0, |d| {
                d.child(
                    div()
                        .text_xs()
                        .text_color(hx.tx2)
                        .child(format!("…and {more} more")),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .pt_1()
                    .child(send)
                    .child(dismiss),
            )
            .when_some(why_off, |d, why| {
                d.child(div().text_xs().text_color(hx.tx2).child(why))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::pr_watch::{NewsComment, PrNews};

    fn comment(author: &str, body: &str) -> NewsComment {
        NewsComment {
            author: author.into(),
            body: body.into(),
            ..Default::default()
        }
    }

    #[test]
    fn card_label_lines() {
        let news = PrNews {
            pr_url: "u".into(),
            comments: vec![comment("a", "x"), comment("b", "y")],
            ci_failed_head: Some("h".into()),
            conflict_base: Some("main".into()),
            ..Default::default()
        };
        assert_eq!(
            label_lines(&news),
            ["2 new review comments", "CI failed", "Merge conflict"]
        );
        assert!(label_lines(&PrNews::default()).is_empty());
    }

    #[test]
    fn card_comments_show_three_first_lines() {
        let news = PrNews {
            comments: vec![
                comment("bob", "\n  Rename this.  \nIt reads badly."),
                comment("ann", "Nit"),
                comment("ci-bot[bot]", "   "),
                comment("eve", "Last"),
            ],
            ..Default::default()
        };
        let (shown, more) = comment_lines(&news, 3);
        assert_eq!(
            shown,
            [
                ("@bob".to_string(), "Rename this.".to_string()),
                ("@ann".to_string(), "Nit".to_string()),
                ("@ci-bot[bot]".to_string(), String::new()),
            ]
        );
        assert_eq!(more, 1);
        let (shown, more) = comment_lines(&PrNews::default(), 3);
        assert!(shown.is_empty());
        assert_eq!(more, 0);
    }
}
