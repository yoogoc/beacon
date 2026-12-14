//! Namespace, label, and field filter popovers for the resource toolbar.
use super::*;

impl ClusterView {
    /// What the picker's button says.
    fn scope_label(&self) -> SharedString {
        match self.scoped_to.len() {
            0 => SharedString::from(ALL_NAMESPACES),
            1 => SharedString::from(self.scoped_to.iter().next().cloned().unwrap_or_default()),
            many => SharedString::from(format!("{many} namespaces")),
        }
    }

    /// A searchable namespace picker with separate single- and multi-select targets.
    ///
    /// Two click targets per row, and the difference between them is the whole
    /// design: **the tick box adds and removes, the name picks that one and
    /// nothing else**. Multi-select is what you get for reaching for a
    /// checkbox, so the ordinary case -- one namespace, chosen by name --
    /// stays a single click that also closes the menu. Everywhere else,
    /// including `#` in the palette, is single-select as it always was.
    ///
    /// Not a `Select`: that component picks one of a list, and this has to do
    /// both. The contents are built with an `App` rather than this view's
    /// `Context`, so the handlers go back through a weak handle -- which also
    /// stops an open menu from keeping a closed tab's view alive.
    pub(super) fn render_namespace_picker(
        &self,
        layout: toolbar::Layout,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let view = cx.entity().downgrade();
        let selected = self.scoped_to.clone();
        let mut names = self.namespace_names.clone();
        let input = self.picker_search.clone();
        let query = input.read(cx).value();
        let search = OptionSearch::new(&query);
        // Keep search results alphabetical, matching the first result picked by Enter.
        if self.namespace_menu_open
            && query.trim().is_empty()
            && !self.namespace_menu_pinned.is_empty()
        {
            names.sort_by_key(|name| !self.namespace_menu_pinned.contains(name.as_ref()));
        }

        let toggling = view.clone();
        let opening = view.clone();
        let manual_allowed = self.namespace_list_denied;

        Popover::new("namespace-picker")
            .p_1p5()
            .open(self.namespace_menu_open)
            .track_focus(&input.read(cx).focus_handle(cx))
            .on_open_change(move |open, window, cx| {
                let open = *open;
                let _ = opening.update(cx, |view, cx| {
                    view.namespace_menu_open = open;
                    if open {
                        view.namespace_menu_pinned.clone_from(&view.scoped_to);
                        view.filter_menu_open = None;
                        view.label_menu_open = false;
                        view.list_settings.close();
                        view.picker_search
                            .update(cx, |input, cx| input.set_value("", window, cx));
                    }
                    cx.notify();
                });
            })
            .trigger(
                Button::new("namespace-picker-trigger")
                    .small()
                    .secondary()
                    .icon(Icon::new(gpui_kit::assets::IconName::Layers))
                    .when(layout != toolbar::Layout::Minimal, |button| {
                        button
                            .label(self.scope_label())
                            .dropdown_caret(true)
                            .max_w(px(180.))
                    })
                    .accessibility_label(
                        crate::i18n::message(
                            "messages.namespace",
                            &[("value0", (self.scope_label()).to_string())],
                        )
                        .to_string(),
                    )
                    .tooltip(
                        crate::i18n::message(
                            "messages.namespace",
                            &[("value0", (self.scope_label()).to_string())],
                        )
                        .to_string(),
                    ),
            )
            .content(move |_, _, cx| {
                let everything = selected.is_empty();
                let muted = cx.theme().muted_foreground;
                let names: Vec<_> = names
                    .iter()
                    .filter(|name| search.matches(name))
                    .cloned()
                    .collect();

                let rows = names.iter().map(|name| {
                    let ticked = selected.contains(name.as_ref());

                    let box_view = toggling.clone();
                    let toggled = name.clone();
                    let tick = checkbox(SharedString::from(format!("ns-tick-{name}")))
                        .checked(ticked)
                        .accessibility_label(
                            crate::i18n::message(
                                "messages.include_namespace_name",
                                &[("name", (name).to_string())],
                            )
                            .to_string(),
                        )
                        .tooltip(crate::i18n::text("Add or remove this namespace"))
                        .on_click(move |_, window, cx| {
                            let toggled = toggled.to_string();
                            let _ = box_view.update(cx, |view, cx| {
                                view.toggle_namespace(&toggled, window, cx);
                            });
                        });

                    let name_view = toggling.clone();
                    let only = name.clone();
                    let label = div()
                        .id(SharedString::from(format!("ns-only-{name}")))
                        .role(Role::Button)
                        .aria_label(
                            crate::i18n::message(
                                "messages.only_namespace_name",
                                &[("name", (name).to_string())],
                            )
                            .to_string(),
                        )
                        .test_support()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .flex()
                        .items_center()
                        .truncate()
                        .cursor_pointer()
                        .child(name.clone())
                        .on_click(move |_, window, cx| {
                            let only = only.to_string();
                            let _ = name_view.update(cx, |view, cx| {
                                view.set_namespace(Some(only), window, cx);
                                view.namespace_menu_open = false;
                                cx.notify();
                            });
                        });

                    h_flex()
                        .id(SharedString::from(format!("namespace-option-{name}")))
                        .test_support()
                        .w_full()
                        .h(toolbar::picker_row_height(cx))
                        .flex_shrink_0()
                        .gap_1()
                        .px_1()
                        .rounded(px(4.))
                        .text_size(cx.theme().font_size * 0.8125)
                        .line_height(relative(1.))
                        .when(ticked, |row| row.bg(cx.theme().muted.opacity(0.65)))
                        .hover(|row| row.bg(cx.theme().muted))
                        .items_center()
                        .child(tick)
                        .child(label)
                });

                let all_view = toggling.clone();
                let all = toolbar::picker_choice("ns-all", ALL_NAMESPACES, everything, cx)
                    .on_click(move |_, window, cx| {
                        let _ = all_view.update(cx, |view, cx| {
                            view.set_namespace(None, window, cx);
                            view.namespace_menu_open = false;
                            cx.notify();
                        });
                    });

                let typed = query.trim().to_string();
                let manual_choice = (manual_allowed
                    && picker_search::is_valid_namespace_name(&typed)
                    && !names.iter().any(|name| name.as_ref() == typed))
                .then(|| {
                    let manual_view = toggling.clone();
                    let chosen = typed.clone();
                    toolbar::picker_choice(
                        "ns-manual-use",
                        crate::i18n::message("messages.use_namespace_name", &[("name", typed)])
                            .to_string(),
                        false,
                        cx,
                    )
                    .on_click(move |_, window, cx| {
                        let chosen = chosen.clone();
                        let _ = manual_view.update(cx, |view, cx| {
                            view.manual_namespaces.insert(chosen.clone());
                            view.refresh_namespace_names();
                            view.set_namespace(Some(chosen), window, cx);
                            view.namespace_menu_open = false;
                            cx.notify();
                        });
                    })
                });

                v_flex()
                    .w(px(244.))
                    // Bounded *and* allowed to shrink. A flex child's automatic
                    // minimum size is its content, which beats `max_h` -- so
                    // without `min_h_0` a long list ignores the cap, grows past
                    // the menu and is simply clipped, with no way to scroll to
                    // the rest of it.
                    .min_h_0()
                    .max_h(px(360.))
                    .gap_0p5()
                    .text_color(cx.theme().foreground)
                    .child(toolbar::picker_search("namespace-search", &input, cx))
                    .child(all)
                    .children(manual_choice)
                    .child(
                        div()
                            .id("namespace-list")
                            .min_h_0()
                            .flex_1()
                            .overflow_y_scrollbar()
                            .child(v_flex().gap_0p5().children(rows)),
                    )
                    .when(
                        names.is_empty()
                            && !(manual_allowed
                                && picker_search::is_valid_namespace_name(query.trim())),
                        |this| {
                            this.child(
                                div()
                                    .py_2()
                                    .text_sm()
                                    .text_color(muted)
                                    .child(crate::i18n::text("No matching namespaces")),
                            )
                        },
                    )
            })
    }

    /// Apply a validated draft locally, preserving the shared resource watch.
    pub(super) fn apply_label_filter(
        &mut self,
        close_menu: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let query = self.label_input.read(cx).value().to_string();
        let result = self.table.update(cx, |state, cx| {
            let changed = state.delegate_mut().set_label_filter(&query)?;
            if changed {
                state.scroll_to_row(0, cx);
                cx.notify();
            }
            Ok::<_, String>(())
        });
        match result {
            Ok(()) => {
                self.label_error = None;
                if close_menu {
                    self.label_menu_open = false;
                    // The popover's input survives after its contents unmount.
                    self.row_search.read(cx).focus_handle(cx).focus(window, cx);
                }
            }
            Err(error) => {
                self.label_error = Some(
                    crate::i18n::message(
                        "messages.invalid_label_selector_error_the_current_filter_is_unchanged",
                        &[("error", (error).to_string())],
                    )
                    .to_string(),
                )
            }
        }
        cx.notify();
    }

    pub(super) fn toggle_label(
        &mut self,
        key: &str,
        value: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let result = beacon_kube::labels::LabelSelector::parse(&self.label_input.read(cx).value())
            .and_then(|mut selector| {
                selector.toggle_equality(key, value)?;
                Ok(selector.to_string())
            });
        match result {
            Ok(query) => {
                self.label_input
                    .update(cx, |input, cx| input.set_value(query, window, cx));
                self.apply_label_filter(false, window, cx);
            }
            Err(error) => {
                self.label_error = Some(
                    crate::i18n::message(
                        "messages.invalid_label_selector_error_the_current_filter_is_unchanged",
                        &[("error", (error).to_string())],
                    )
                    .to_string(),
                );
                cx.notify();
            }
        }
    }

    pub(super) fn render_label_picker(
        &self,
        layout: toolbar::Layout,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let table = self.table.read(cx).delegate();
        let selector = table.label_selector().clone();
        let selected = table.label_filter().to_string();
        // Collect suggestions only while open, never on table ticks.
        let values = if self.label_menu_open {
            table.label_values()
        } else {
            Vec::new()
        };
        let input = self.label_input.clone();
        let search_input = self.picker_search.clone();
        let search = OptionSearch::new(search_input.read(cx).value().as_ref());
        let error = self.label_error.clone();
        let opening = cx.entity().downgrade();
        let choosing = opening.clone();
        Popover::new("label-filter")
            .open(self.label_menu_open)
            .on_open_change(move |open, window, cx| {
                let _ = opening.update(cx, |view, cx| {
                    view.label_menu_open = *open;
                    if *open {
                        view.filter_menu_open = None;
                        view.namespace_menu_open = false;
                        view.list_settings.close();
                        view.picker_search
                            .update(cx, |input, cx| input.set_value("", window, cx));
                        view.label_input.read(cx).focus_handle(cx).focus(window, cx);
                    } else {
                        view.row_search.read(cx).focus_handle(cx).focus(window, cx);
                    }
                    cx.notify();
                });
            })
            .trigger(
                toolbar::filter_button("label-filter-trigger", gpui_kit::assets::IconName::Tags,
                    if layout == toolbar::Layout::Minimal { if selector.is_empty() { "All".into() } else { selector.len().to_string() } }
                    else if selector.is_empty() { "Labels: All".into() } else { crate::i18n::message("messages.labels", &[("value0", (selector.len()).to_string())]).to_string() },
                    !selector.is_empty(), cx)
                    .accessibility_label(if selected.is_empty() { "Labels: All".into() } else { format!("Labels: {selected}") })
                    .tooltip(if selected.is_empty() { "Filter resources by labels".into() } else { selected }),
            )
            .content(move |_, _, cx| {
                let applying = choosing.clone();
                let clearing = choosing.clone();
                let matching: Vec<_> = values.iter()
                    .filter(|(key, value)| search.matches(&format!("{key}={value}")))
                    .collect();
                let hint = if values.is_empty() {
                    Some("No labels in this scope. You can still enter a selector.".to_string())
                } else if matching.is_empty() {
                    Some("No matching labels.".to_string())
                } else if matching.len() > 200 {
                    Some(crate::i18n::message("messages.showing_200_of_matching_labels_refine_your_search_to_find_more", &[("value0", (matching.len()).to_string())]).to_string())
                } else {
                    None
                };
                let rows = matching.iter().take(200).map(|(key, value)| {
                    let view = choosing.clone();
                    let key = key.clone();
                    let value = value.clone();
                    let label = format!("{key}={value}");
                    checkbox(SharedString::from(format!("label-choice-{label}")))
                        .w_full().h(toolbar::picker_row_height(cx)).px_2()
                        .checked(selector.has_equality(&key, &value))
                        .label(label.clone())
                        .accessibility_label(label)
                        .on_click(move |_, window, cx| {
                            let _ = view.update(cx, |view, cx| view.toggle_label(&key, &value, window, cx));
                        })
                });
                v_flex().w(px(430.)).min_h_0().max_h(px(540.)).gap_2()
                    .text_sm().text_color(cx.theme().foreground)
                    .child(h_flex().items_center().gap_1()
                        .child(div().font_weight(FontWeight::MEDIUM).child(crate::i18n::text("Label selector")))
                        .child(Button::new("label-selector-help").xsmall().ghost()
                            .icon(Icon::new(gpui_kit::assets::IconName::Info).size(px(13.)))
                            .text_color(cx.theme().muted_foreground)
                            .accessibility_label(crate::i18n::text("Label selector syntax"))
                            .tooltip(crate::i18n::text("Use =, ==, !=, in, notin, key or !key. Commas require all conditions. Press Enter to apply."))))
                    .child(Input::new(&input).small())
                    .child(h_flex().gap_2()
                        .child(Button::new("apply-label-filter").small().primary().label(crate::i18n::text("Apply"))
                            .on_click(move |_, window, cx| { let _ = applying.update(cx, |view, cx| view.apply_label_filter(true, window, cx)); }))
                        .child(Button::new("clear-label-filter").small().ghost().label(crate::i18n::text("Clear labels"))
                            .on_click(move |_, window, cx| { let _ = clearing.update(cx, |view, cx| {
                                view.label_input.update(cx, |input, cx| input.set_value("", window, cx));
                                view.apply_label_filter(true, window, cx);
                            }); }))
                    )
                    .children(error.clone().map(|error| div().text_xs().text_color(cx.theme().tone(Tone::Critical))
                        .child(crate::copyable_text::copyable_text("label-filter-error", error))))
                    .child(toolbar::picker_search("label-options-search", &search_input, cx))
                    .children(hint.map(|hint| div().text_xs().text_color(cx.theme().muted_foreground).child(hint)))
                    .child(div().id("label-filter-values").min_h_0().flex_1().overflow_y_scrollbar()
                        .child(v_flex().gap_0p5().children(rows)))
            })
    }

    /// Keep mouse choices and keyboard confirmation in the same order, even
    /// when the active value has disappeared from the current resource list.
    pub(super) fn field_picker_values(&self, field: Field, cx: &App) -> Vec<String> {
        let table = self.table.read(cx);
        let selected = table.delegate().field_filter(field).map(str::to_owned);
        let mut types = table.delegate().filter_values(field);
        if let Some(value) = &selected
            && !types.contains(value)
        {
            types.push(value.clone());
            types.sort();
        }
        types
    }

    /// Exact facets come from all watched objects, including currently hidden rows.
    pub(super) fn render_field_picker(
        &self,
        field: Field,
        layout: toolbar::Layout,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let selected = self
            .table
            .read(cx)
            .delegate()
            .field_filter(field)
            .map(str::to_owned);
        let open = self.filter_menu_open == Some(field);
        let types = if open {
            self.field_picker_values(field, cx)
        } else {
            Vec::new()
        };
        let label = selected.clone().unwrap_or_else(|| "All".to_string());
        let input = self.picker_search.clone();
        let search = OptionSearch::new(input.read(cx).value().as_ref());
        let opening = cx.entity().downgrade();
        let choosing = opening.clone();

        Popover::new(SharedString::from(format!("filter-{field:?}")))
            .p_1p5()
            .open(open)
            .track_focus(&input.read(cx).focus_handle(cx))
            .on_open_change(move |open, window, cx| {
                let _ = opening.update(cx, |view, cx| {
                    if *open {
                        view.filter_menu_open = Some(field);
                        view.namespace_menu_open = false;
                        view.label_menu_open = false;
                        view.list_settings.close();
                        view.picker_search
                            .update(cx, |input, cx| input.set_value("", window, cx));
                    } else if view.filter_menu_open == Some(field) {
                        view.filter_menu_open = None;
                    }
                    cx.notify();
                });
            })
            .trigger(
                toolbar::filter_button(
                    SharedString::from(format!("filter-trigger-{field:?}")),
                    toolbar::field_icon(field),
                    if layout == toolbar::Layout::Minimal {
                        label.clone()
                    } else {
                        format!("{}: {label}", field.label())
                    },
                    selected.is_some(),
                    cx,
                )
                .max_w(px(if layout == toolbar::Layout::Minimal {
                    100.
                } else {
                    140.
                }))
                .accessibility_label(crate::i18n::filter_text(&format!(
                    "{}: {label}",
                    field.label()
                )))
                .tooltip(crate::i18n::filter_text(&format!(
                    "{}: {label}",
                    field.label()
                ))),
            )
            .content(move |_, _, cx| {
                let matching: Vec<_> = types
                    .iter()
                    .filter(|value| search.matches(value))
                    .cloned()
                    .collect();
                let choices = std::iter::once(None)
                    .chain(matching.iter().cloned().map(Some))
                    .map(|value| {
                        let name = value.as_deref().unwrap_or("All");
                        let is_selected = selected == value;
                        let view = choosing.clone();
                        toolbar::picker_choice(
                            SharedString::from(format!("filter-{field:?}-{name}")),
                            name.to_string(),
                            is_selected,
                            cx,
                        )
                        .on_click(move |_, _, cx| {
                            let value = value.clone();
                            let _ = view.update(cx, |view, cx| {
                                view.table.update(cx, |state, cx| {
                                    if state.delegate_mut().set_field_filter(field, value) {
                                        state.scroll_to_row(0, cx);
                                        cx.notify();
                                    }
                                });
                                view.filter_menu_open = None;
                                cx.notify();
                            });
                        })
                    });

                v_flex()
                    .w(px(240.))
                    .min_h_0()
                    .max_h(px(360.))
                    .gap_1()
                    .text_sm()
                    .text_color(cx.theme().foreground)
                    .child(toolbar::picker_search(
                        SharedString::from(format!("filter-search-{field:?}")),
                        &input,
                        cx,
                    ))
                    .child(
                        div()
                            .id(SharedString::from(format!("filter-list-{field:?}")))
                            .role(Role::ListBox)
                            .aria_label(format!("{} options", field.label()))
                            .min_h_0()
                            .flex_1()
                            .overflow_y_scrollbar()
                            .child(v_flex().gap_0p5().children(choices)),
                    )
                    .when(matching.is_empty(), |this| {
                        this.child(
                            div()
                                .px_2()
                                .py_1()
                                .text_color(cx.theme().muted_foreground)
                                .child(crate::i18n::text("No matching options")),
                        )
                    })
            })
    }
}
