//! **Merge pull request**, from a task row's menu: the dialog that offers
//! the repository's allowed merge methods, says why a merge is blocked, shows
//! `gh`'s error as is, and once merged offers to archive the task.

use super::super::*;
use super::dialogs::{Tone, dialog_button};
use forge::{MergeMethod, MergeMethods, MergeOutcome, PrState};

/// Why the PR cannot be merged yet, or `None` when nothing we know of stops
/// it (`gh` still has the last word).
pub(crate) fn merge_blocked_reason(draft: bool, conflicting: bool) -> Option<&'static str> {
    if draft {
        Some("This pull request is a draft")
    } else if conflicting {
        Some("This pull request has merge conflicts")
    } else {
        None
    }
}

/// The methods to offer, squash first: only those the repository allows.
pub(crate) fn method_order(m: &MergeMethods) -> Vec<MergeMethod> {
    [
        (m.squash, MergeMethod::Squash),
        (m.merge, MergeMethod::Merge),
        (m.rebase, MergeMethod::Rebase),
    ]
    .into_iter()
    .filter_map(|(allowed, method)| allowed.then_some(method))
    .collect()
}

/// What a row's menu would merge: the member's PR, when the row is a task's
/// (`task_id`) and the PR is open or draft with a URL. Plain worktrees,
/// merged or closed PRs, and members an active factory run owns
/// (`factory_owned`: the PR is the run's business) get no item.
pub(crate) fn merge_target(
    task_id: Option<&str>,
    worktree_id: &str,
    pr: Option<&forge::PrInfo>,
    factory_owned: bool,
) -> Option<MergeTarget> {
    let pr = pr?;
    if factory_owned || !matches!(pr.state, PrState::Open | PrState::Draft) {
        return None;
    }
    Some(MergeTarget {
        task_id: task_id?.to_string(),
        worktree_id: worktree_id.to_string(),
        number: pr.number,
        url: pr.url.clone()?,
        draft: pr.state == PrState::Draft,
    })
}

/// The dialog's PR line: number and title, or the number alone when the
/// title is not known.
fn merge_pr_line(number: u64, title: Option<&str>) -> String {
    match title {
        Some(t) if !t.trim().is_empty() => format!("#{number} · {t}"),
        _ => format!("#{number}"),
    }
}

/// What the dialog says once `gh` accepted the merge: its title, its line,
/// and whether to offer **Archive task** (only once merged). `members`: how
/// many worktrees the task has, all of which archiving removes.
fn merge_done_copy(outcome: MergeOutcome, number: u64, members: usize) -> (String, String, bool) {
    match outcome {
        MergeOutcome::Merged => {
            let line = if members > 1 {
                format!(
                    "The branch is kept. Archiving the task removes all {members} of its worktrees, not just this one."
                )
            } else {
                "The branch is kept. Archive the task to remove its worktree.".to_string()
            };
            (format!("Merged #{number}"), line, true)
        }
        MergeOutcome::Queued => (
            "Added to the merge queue".to_string(),
            format!("GitHub merges #{number} once the queue's checks pass."),
            false,
        ),
        MergeOutcome::Unconfirmed => (
            format!("Asked GitHub to merge #{number}"),
            "It has not confirmed the merge yet: check the pull request.".to_string(),
            false,
        ),
    }
}

impl HarnessWorkspace {
    /// The PR's title, from the forge status the row showed, while it is
    /// still known.
    fn merge_dialog_pr_title(&self, dialog: &MergeDialog) -> Option<String> {
        let branch = self
            .task_store
            .get(&dialog.task_id)?
            .members
            .iter()
            .find(|m| m.worktree_id == dialog.worktree_id)?
            .branch
            .clone();
        self.worktree_pull_request(&dialog.worktree_id, &branch)
            .map(|pr| pr.title.clone())
    }

    /// One merge method, as a radio choice.
    fn merge_method_row(
        &self,
        hx: &HarnessTheme,
        method: MergeMethod,
        chosen: bool,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let dot = div()
            .flex_none()
            .size(px(14.0))
            .rounded_full()
            .border_1()
            .border_color(if chosen { hx.accent } else { hx.border2 })
            .flex()
            .items_center()
            .justify_center()
            .when(chosen, |d| {
                d.child(div().size(px(6.0)).rounded_full().bg(hx.accent))
            });
        div()
            .id(method.flag())
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(if chosen { tint(hx.accent, 0.6) } else { hx.border2 })
            .when(chosen, |d| d.bg(tint(hx.accent, 0.1)))
            .text_sm()
            .text_color(hx.tx0)
            .role(gpui::Role::RadioButton)
            .aria_label(method.label())
            .when(enabled, |d| {
                d.cursor_pointer()
                    .hover(|d| d.bg(hx.surface_hover))
                    .on_click(cx.listener(move |ws, _, _, cx| {
                        ws.choose_merge_method(method, cx)
                    }))
            })
            .when(!enabled, |d| d.opacity(0.6))
            .child(dot)
            .child(method.label())
    }

    /// The merge dialog: the PR, the repository's allowed methods (squash
    /// first, preselected), why a merge is blocked, gh's error as is, and
    /// **Merge** / **Cancel**. Once merged: **Archive task** and **Close**.
    pub(crate) fn render_merge_dialog(
        &self,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let dialog = self.merge_dialog.as_ref()?;
        let number = dialog.number;
        let title = self.merge_dialog_pr_title(dialog);
        let pr_line = div()
            .text_sm()
            .text_color(hx.tx1)
            .child(merge_pr_line(number, title.as_deref()));

        if let Some(outcome) = dialog.done {
            let members = self
                .task_store
                .get(&dialog.task_id)
                .map_or(1, |t| t.members.len());
            let (heading, line, offer_archive) = merge_done_copy(outcome, number, members);
            let close_tone = if offer_archive { Tone::Neutral } else { Tone::Primary };
            let card = self
                .dialog_card(hx, heading, cx)
                .child(pr_line)
                .child(
                    div()
                        .text_sm()
                        .text_color(hx.tx1)
                        .whitespace_normal()
                        .child(line),
                )
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .mt_1()
                        .child(
                            dialog_button(hx, "merge-close", "Close", close_tone).on_click(
                                cx.listener(|ws, _, _, cx| ws.close_merge_dialog(cx)),
                            ),
                        )
                        .when(offer_archive, |d| {
                            d.child(
                                dialog_button(hx, "merge-archive", "Archive task", Tone::Primary)
                                    .on_click(cx.listener(|ws, _, window, cx| {
                                        ws.archive_merged_task(window, cx)
                                    })),
                            )
                        }),
                );
            return Some(self.dialog_backdrop(
                "merge-backdrop",
                card,
                |ws, _, cx| ws.close_merge_dialog(cx),
                cx,
            ));
        }

        let merging = self.merging_pr(&dialog.url);
        let blocked = merge_blocked_reason(dialog.draft, dialog.conflicting);
        let mut methods = div().flex().flex_col().gap_1();
        let mut no_method: Option<String> = None;
        match &dialog.methods {
            None => {
                methods = methods.child(
                    div()
                        .text_sm()
                        .text_color(hx.tx2)
                        .child("Reading the repository's merge methods…"),
                );
            }
            Some(Err(why)) => no_method = Some(why.clone()),
            Some(Ok(allowed)) => {
                let order = method_order(allowed);
                if order.is_empty() {
                    no_method = Some("This repository allows no merge method".to_string());
                }
                for method in order {
                    let chosen = dialog.chosen == Some(method);
                    methods = methods
                        .child(self.merge_method_row(hx, method, chosen, !merging, cx));
                }
            }
        }
        let can_merge = dialog.chosen.is_some() && !merging && blocked.is_none();
        let red_line = |text: String| {
            div()
                .text_sm()
                .text_color(hx.red)
                .whitespace_normal()
                .child(text)
        };
        let merge_label = if merging { "Merging…" } else { "Merge" };
        let merge_button = dialog_button(hx, "merge-confirm", merge_label, Tone::Neutral)
            .when(can_merge, |d| {
                d.on_click(cx.listener(|ws, _, _, cx| ws.confirm_merge(cx)))
            })
            // Off: no click handler at all, and dimmed.
            .when(!can_merge, |d| d.opacity(0.5).cursor_default());
        // Closes at any time: a running merge goes on, and its answer
        // comes as a note.
        let cancel_label = if merging { "Close" } else { "Cancel" };
        let cancel_button = dialog_button(hx, "merge-cancel", cancel_label, Tone::Primary)
            .on_click(cx.listener(|ws, _, _, cx| ws.close_merge_dialog(cx)));
        let card = self
            .dialog_card(hx, format!("Merge pull request #{number}?"), cx)
            .child(pr_line)
            .child(methods)
            .children(no_method.map(red_line))
            .children(blocked.map(|why| red_line(why.to_string())))
            .children(dialog.error.clone().map(red_line))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .mt_1()
                    .child(cancel_button)
                    .child(merge_button),
            );
        Some(self.dialog_backdrop(
            "merge-backdrop",
            card,
            |ws, _, cx| ws.close_merge_dialog(cx),
            cx,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pr(state: PrState, url: Option<&str>) -> forge::PrInfo {
        forge::PrInfo {
            number: 42,
            state,
            title: "Add a thing".into(),
            url: url.map(str::to_string),
            attach_failed: Vec::new(),
        }
    }

    #[test]
    fn method_order_squash_first_and_only_allowed() {
        let all = MergeMethods { squash: true, merge: true, rebase: true };
        assert_eq!(
            method_order(&all),
            vec![MergeMethod::Squash, MergeMethod::Merge, MergeMethod::Rebase]
        );
        let no_squash = MergeMethods { squash: false, merge: true, rebase: true };
        assert_eq!(method_order(&no_squash), vec![MergeMethod::Merge, MergeMethod::Rebase]);
        let rebase_only = MergeMethods { squash: false, merge: false, rebase: true };
        assert_eq!(method_order(&rebase_only), vec![MergeMethod::Rebase]);
        let squash_rebase = MergeMethods { squash: true, merge: false, rebase: true };
        assert_eq!(
            method_order(&squash_rebase),
            vec![MergeMethod::Squash, MergeMethod::Rebase]
        );
        let none = MergeMethods { squash: false, merge: false, rebase: false };
        assert!(method_order(&none).is_empty());
    }

    #[test]
    fn merge_blocked_reasons() {
        assert_eq!(merge_blocked_reason(false, false), None);
        assert_eq!(
            merge_blocked_reason(true, false),
            Some("This pull request is a draft")
        );
        assert_eq!(
            merge_blocked_reason(false, true),
            Some("This pull request has merge conflicts")
        );
        // A draft says so first: undrafting it is the first thing to do.
        assert_eq!(
            merge_blocked_reason(true, true),
            Some("This pull request is a draft")
        );
    }

    #[test]
    fn pr_line_without_a_title_is_the_number() {
        assert_eq!(merge_pr_line(42, Some("Add a thing")), "#42 · Add a thing");
        assert_eq!(merge_pr_line(42, None), "#42");
        assert_eq!(merge_pr_line(42, Some("  ")), "#42");
    }

    #[test]
    fn done_copy_offers_archive_only_once_merged() {
        let (h, line, archive) = merge_done_copy(MergeOutcome::Merged, 42, 1);
        assert_eq!(h, "Merged #42");
        assert_eq!(line, "The branch is kept. Archive the task to remove its worktree.");
        assert!(archive);
        let (_, line, archive) = merge_done_copy(MergeOutcome::Merged, 42, 3);
        assert_eq!(
            line,
            "The branch is kept. Archiving the task removes all 3 of its worktrees, not just this one."
        );
        assert!(archive);
        let (h, line, archive) = merge_done_copy(MergeOutcome::Queued, 42, 1);
        assert_eq!(h, "Added to the merge queue");
        assert_eq!(line, "GitHub merges #42 once the queue's checks pass.");
        assert!(!archive);
        let (h, _, archive) = merge_done_copy(MergeOutcome::Unconfirmed, 42, 1);
        assert_eq!(h, "Asked GitHub to merge #42");
        assert!(!archive);
    }

    #[test]
    fn merge_item_only_for_open_task_prs() {
        let url = "https://github.com/o/r/pull/42";
        let open = pr(PrState::Open, Some(url));
        assert_eq!(
            merge_target(Some("t"), "w", Some(&open), false),
            Some(MergeTarget {
                task_id: "t".into(),
                worktree_id: "w".into(),
                number: 42,
                url: url.into(),
                draft: false,
            })
        );
        let draft = pr(PrState::Draft, Some(url));
        assert!(merge_target(Some("t"), "w", Some(&draft), false).is_some_and(|t| t.draft));
        // A plain worktree (no task) never offers it.
        assert_eq!(merge_target(None, "w", Some(&open), false), None);
        // Nothing to merge: merged, closed, no PR, or no URL to merge by.
        assert_eq!(merge_target(Some("t"), "w", Some(&pr(PrState::Merged, Some(url))), false), None);
        assert_eq!(merge_target(Some("t"), "w", Some(&pr(PrState::Closed, Some(url))), false), None);
        assert_eq!(merge_target(Some("t"), "w", None, false), None);
        assert_eq!(merge_target(Some("t"), "w", Some(&pr(PrState::Open, None)), false), None);
        // A member an active factory run owns: the run merges it.
        assert_eq!(merge_target(Some("t"), "w", Some(&open), true), None);
    }
}
