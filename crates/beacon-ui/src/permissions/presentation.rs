use super::*;
use crate::{
    i18n::{message, text},
    theme::Tone,
};
use gpui_kit::component::{
    Icon,
    tab::{Tab, TabBar},
};
use gpui_kit::{assets::IconName, base::StyledExt as _};

pub(super) fn field(label: &str, control: impl IntoElement, cx: &App) -> Div {
    v_flex()
        .flex_1()
        .min_w_0()
        .gap_1()
        .child(
            div()
                .text_xs()
                .font_medium()
                .text_color(cx.theme().muted_foreground)
                .child(text(label)),
        )
        .child(control)
}

impl Permissions {
    fn identity_panel(&self, cx: &Context<Self>) -> impl IntoElement {
        let modes = [
            (Mode::Current, "Current user"),
            (Mode::ServiceAccount, "Service account"),
            (Mode::User, "User"),
            (Mode::Group, "Group"),
        ];
        v_flex()
            .id("permission-identity")
            .w(px(210.))
            .h_full()
            .flex_shrink_0()
            .overflow_y_scrollbar()
            .bg(cx.theme().sidebar)
            .border_r_1()
            .border_color(cx.theme().border)
            .p_4()
            .gap_4()
            .child(div().text_sm().font_semibold().child(text("Check as")))
            .child(v_flex().gap_1().children(modes.into_iter().enumerate().map(
                |(i, (mode, label))| {
                    let active = self.mode == mode;
                    Button::new(("permission-subject-mode", i))
                        .ghost()
                        .w_full()
                        .selected(active)
                        .accessibility_label(text(label))
                        .child(
                            h_flex()
                                .flex_1()
                                .justify_between()
                                .child(text(label))
                                .when(active, |row| row.child(Icon::new(IconName::Check).size_3())),
                        )
                        .on_click(cx.listener(move |view, _, _, cx| {
                            if view.mode != mode {
                                view.picker = None;
                                view.name.clear();
                                view.mode = mode;
                                view.invalidate(cx);
                            }
                        }))
                },
            )))
            .when(self.mode != Mode::Current, |panel| {
                panel.child(
                    v_flex()
                        .gap_3()
                        .pt_4()
                        .border_t_1()
                        .border_color(cx.theme().border)
                        .when(self.mode == Mode::ServiceAccount, |form| {
                            form.child(self.choice_field(Field::AccountNamespace, cx))
                        })
                        .child(self.choice_field(
                            match self.mode {
                                Mode::ServiceAccount => Field::Account,
                                Mode::Group => Field::Group,
                                _ => Field::User,
                            },
                            cx,
                        ))
                        .when(self.mode == Mode::User, |form| {
                            form.child(self.choice_field(Field::Groups, cx))
                        }),
                )
            })
            .when_some(
                match self.mode {
                    Mode::Current => Some("Uses this cluster connection’s credentials."),
                    Mode::User => Some("Select the groups to include in this check."),
                    Mode::Group => Some("Checks the permissions granted to this group."),
                    Mode::ServiceAccount => None,
                },
                |panel, hint| {
                    panel.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(text(hint)),
                    )
                },
            )
    }

    fn page_tabs(&self, cx: &Context<Self>) -> impl IntoElement {
        TabBar::new("permission-pages")
            .underline()
            .w_full()
            .px_4()
            .selected_index(usize::from(self.page == Page::Bindings))
            .child(Tab::new().label(text("Check access")))
            .child(Tab::new().label(text("Role bindings")))
            .on_click(cx.listener(|view, index: &usize, window, cx| {
                view.picker = None;
                view.page = if *index == 0 {
                    Page::Check
                } else {
                    Page::Bindings
                };
                if view.page == Page::Bindings && view.dirty {
                    view.inspect(window, cx);
                }
                cx.notify();
            }))
    }

    fn access_form(&self, cx: &Context<Self>) -> impl IntoElement {
        let limits: Vec<_> = [self.subresource.as_str(), self.object_name.as_str()]
            .into_iter()
            .filter(|v| !v.is_empty())
            .collect();
        let mut details = text("Subresource and object name").to_string();
        if !self.advanced && !limits.is_empty() {
            details.push_str(&format!(" · {}", limits.join(" / ")));
        }
        v_flex()
            .id("permission-check-page")
            .flex_1()
            .min_h_0()
            .overflow_y_scrollbar()
            .p_6()
            .gap_5()
            .child(
                div()
                    .text_lg()
                    .font_semibold()
                    .child(text("Can this identity perform an action?")),
            )
            .child(
                h_flex()
                    .gap_3()
                    .child(div().w(px(152.)).child(field(
                        "Verb",
                        Select::new(&self.verb).accessibility_label(text("Verb")),
                        cx,
                    )))
                    .child(field(
                        "Resource type",
                        Select::new(&self.resource).accessibility_label(text("Resource type")),
                        cx,
                    )),
            )
            .child(div().child(self.choice_field(Field::Namespace, cx)))
            .child(
                v_flex()
                    .items_start()
                    .gap_3()
                    .child(
                        Button::new("permission-details")
                            .small()
                            .ghost()
                            .icon(Icon::new(if self.advanced {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            }))
                            .label(details)
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.picker = None;
                                view.advanced = !view.advanced;
                                cx.notify();
                            })),
                    )
                    .when(self.advanced, |form| {
                        form.child(
                            h_flex()
                                .w_full()
                                .gap_3()
                                .child(self.choice_field(Field::Subresource, cx))
                                .child(self.choice_field(Field::Object, cx)),
                        )
                    }),
            )
            .child(
                h_flex().child(
                    Button::new("permission-can-i")
                        .primary()
                        .icon(Icon::new(IconName::ShieldCheck))
                        .label(text(if self.checking {
                            "Checking…"
                        } else {
                            "Check permission"
                        }))
                        .disabled(self.checking)
                        .on_click(cx.listener(|view, _, window, cx| view.check(window, cx))),
                ),
            )
            .when_some(self.answer.as_ref(), |page, (decision, detail)| {
                let (label, icon, tone) = match decision {
                    Decision::Allowed => ("Allowed", IconName::CircleCheck, Tone::Healthy),
                    Decision::Denied => ("Denied", IconName::Lock, Tone::Critical),
                    Decision::Unknown => ("Unable to check", IconName::Info, Tone::Warning),
                };
                page.child(
                    v_flex()
                        .id("permission-answer")
                        .test_support()
                        .rounded_lg()
                        .p_4()
                        .gap_2()
                        .bg(cx.theme().tone_surface(tone))
                        .child(
                            h_flex()
                                .gap_2()
                                .text_color(cx.theme().tone(tone))
                                .font_semibold()
                                .child(Icon::new(icon).size_4())
                                .child(text(label)),
                        )
                        .child(
                            div()
                                .text_sm()
                                .child(copyable_text("permission-answer-text", detail.clone())),
                        ),
                )
            })
    }

    fn link(
        &self,
        id: impl Into<ElementId>,
        kind: &str,
        target: &ObjectRef,
        disabled: bool,
        cx: &Context<Self>,
    ) -> Button {
        let known = self
            .session
            .discovery()
            .kinds()
            .iter()
            .find(|candidate| {
                candidate.resource.group == rbac::GROUP && candidate.resource.kind == kind
            })
            .cloned()
            .map(Arc::new);
        let target = target.clone();
        Button::new(id)
            .ghost()
            .small()
            .icon(Icon::new(IconName::Link))
            .max_w_full()
            .label(format!("{kind} · {}", target.name))
            .tooltip(target.name.clone())
            .disabled(disabled || known.is_none())
            .on_click(cx.listener(move |_, _, _, cx| {
                if let Some(kind) = known.clone() {
                    cx.emit(OwnerRequested {
                        kind,
                        target: target.clone(),
                    });
                }
            }))
    }

    fn grant_row(&self, row: usize, cx: &Context<Self>) -> impl IntoElement {
        let index = self.visible[row];
        let grant = &self.grants[index];
        let expanded = self.expanded.contains(&index);
        let scope = grant
            .binding
            .namespace
            .clone()
            .unwrap_or_else(|| text("Cluster-wide").to_string());
        v_flex()
            .id(("permission-grant", row))
            .w_full()
            .test_support()
            .px_6()
            .py_2()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                Button::new(("permission-expand", row))
                    .ghost()
                    .w_full()
                    .accessibility_label(grant.binding.name.clone())
                    .tooltip(grant.binding.name.clone())
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .gap_2()
                            .child(
                                Icon::new(if expanded {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                })
                                .size_3()
                                .flex_shrink_0(),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_medium()
                                    .child(grant.binding.name.clone()),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(if grant.missing {
                                        text("Role unavailable")
                                    } else {
                                        message(
                                            "permissions.rules_count",
                                            &[("count", grant.rules.len().to_string())],
                                        )
                                    }),
                            ),
                    )
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if !view.expanded.remove(&index) {
                            view.expanded.insert(index);
                        }
                        view.list.splice(row..row + 1, 1);
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .pl_6()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(format!(
                        "{} · {} · {scope}",
                        grant.role_kind, grant.role.name
                    )),
            )
            .when(expanded, |group| {
                group.child(
                    v_flex()
                        .mx_2()
                        .my_2()
                        .gap_2()
                        .p_3()
                        .rounded_md()
                        .bg(cx.theme().table_stripe())
                        .child(
                            v_flex()
                                .items_start()
                                .child(self.link(
                                    ("permission-binding", row),
                                    &grant.binding_kind,
                                    &grant.binding,
                                    false,
                                    cx,
                                ))
                                .child(self.link(
                                    ("permission-role", row),
                                    &grant.role_kind,
                                    &grant.role,
                                    grant.missing,
                                    cx,
                                )),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(copyable_text(
                                    ("permission-match", row),
                                    grant.matched_subjects.join(", "),
                                )),
                        )
                        .when(grant.missing, |body| {
                            body.child(div().text_xs().text_color(cx.theme().warning).child(text(
                                "Role is missing or could not be read. No rules are inferred.",
                            )))
                        })
                        .children(grant.rules.iter().enumerate().map(|(i, rule)| {
                            let fields = [
                                ("resources", "Resources"),
                                ("verbs", "Verbs"),
                                ("apiGroups", "API groups"),
                                ("resourceNames", "Names"),
                                ("nonResourceURLs", "URLs"),
                            ];
                            v_flex()
                                .gap_1()
                                .pt_2()
                                .border_t_1()
                                .border_color(cx.theme().border)
                                .children(fields.into_iter().filter_map(|(key, label)| {
                                    let values = rule
                                        .get(key)?
                                        .as_array()?
                                        .iter()
                                        .filter_map(|v| v.as_str())
                                        .map(|v| if v.is_empty() { "core" } else { v })
                                        .collect::<Vec<_>>()
                                        .join(", ");
                                    Some(
                                        h_flex()
                                            .items_start()
                                            .text_xs()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .w(px(76.))
                                                    .flex_shrink_0()
                                                    .text_color(cx.theme().muted_foreground)
                                                    .child(text(label)),
                                            )
                                            .child(div().flex_1().min_w_0().child(copyable_text(
                                                SharedString::from(format!(
                                                    "permission-{row}-{i}-{key}"
                                                )),
                                                values,
                                            ))),
                                    )
                                }))
                        })),
                )
            })
    }

    fn bindings(&self, cx: &Context<Self>) -> impl IntoElement {
        let empty = if self.loading {
            "Loading RBAC sources…"
        } else if self.dirty {
            "Load bindings for this identity and scope."
        } else if self.identity.is_none() || !self.errors.is_empty() {
            "Bindings could not be fully checked. Review the messages above."
        } else if !self.search.read(cx).value().is_empty() {
            "No bindings match your filter."
        } else {
            "No matching bindings in this scope."
        };
        v_flex()
            .flex_1()
            .min_size_0()
            .child(
                v_flex()
                    .px_6()
                    .pt_5()
                    .pb_3()
                    .gap_3()
                    .child(
                        div()
                            .text_lg()
                            .font_semibold()
                            .child(text("Where does access come from?")),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_end()
                            .child(self.choice_field(Field::Namespace, cx))
                            .child(
                                Button::new("permission-inspect")
                                    .outline()
                                    .icon(Icon::new(IconName::RefreshCw))
                                    .label(text(if self.dirty {
                                        "Load bindings"
                                    } else {
                                        "Refresh"
                                    }))
                                    .disabled(self.loading)
                                    .on_click(
                                        cx.listener(|view, _, window, cx| view.inspect(window, cx)),
                                    ),
                            ),
                    )
                    .when(!self.errors.is_empty(), |page| {
                        page.child(
                            v_flex()
                                .id("permission-errors")
                                .max_h(px(90.))
                                .overflow_y_scrollbar()
                                .children(self.errors.iter().enumerate().map(|(i, error)| {
                                    div().text_xs().text_color(cx.theme().warning).child(
                                        copyable_text(("permission-error-text", i), error.clone()),
                                    )
                                })),
                        )
                    })
                    .when(!self.grants.is_empty(), |page| {
                        page.child(
                            Input::new(&self.search)
                                .small()
                                .prefix(Icon::new(IconName::Search).size_3()),
                        )
                    })
                    .when(!self.dirty && !self.loading, |page| {
                        page.child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(message(
                                    "permissions.match_count",
                                    &[("count", self.visible.len().to_string())],
                                )),
                        )
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_size_0()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .when(self.visible.is_empty(), |page| {
                        page.child(
                            div()
                                .id("permission-empty")
                                .test_support()
                                .p_6()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(text(empty)),
                        )
                    })
                    .when(!self.visible.is_empty(), |page| {
                        page.child(
                            list(
                                self.list.clone(),
                                cx.processor(|view, row, _, cx| {
                                    view.grant_row(row, cx).into_any_element()
                                }),
                            )
                            .size_full(),
                        )
                    }),
            )
    }
}

impl Render for Permissions {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .size_full()
            .min_size_0()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .on_action(|_: &crate::app::CloseTab, window, _| window.remove_window())
            .child(
                TitleBar::new().child(
                    h_flex().gap_2().child(text("Permissions")).child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(self.session.id().display_name().to_owned()),
                    ),
                ),
            )
            .child(
                h_flex()
                    .items_start()
                    .flex_1()
                    .min_size_0()
                    .child(self.identity_panel(cx))
                    .child(
                        v_flex()
                            .h_full()
                            .flex_1()
                            .min_size_0()
                            .child(self.page_tabs(cx))
                            .child(match self.page {
                                Page::Check => self.access_form(cx).into_any_element(),
                                Page::Bindings => self.bindings(cx).into_any_element(),
                            }),
                    ),
            )
    }
}
