use super::*;

impl DetailView {
    /// Reviews the draft before the chosen save method. Patch is the default.
    pub fn apply(&mut self, force: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.review_yaml(force, false, window, cx);
    }

    pub(super) fn review_yaml(
        &mut self,
        force: bool,
        latest: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy() {
            return;
        }
        let yaml = self.yaml_editor.read(cx).value().to_string();

        let object = match parse(&yaml) {
            Ok(object) => object,
            Err(error) => {
                self.apply = Apply::Failed(error);
                cx.notify();
                return;
            }
        };

        let base = match parse(&self.yaml_baseline) {
            Ok(base) => base,
            Err(_) => {
                self.apply = Apply::Failed("Reload the resource before saving YAML.".into());
                cx.notify();
                return;
            }
        };
        self.review(base, object, force, latest, window, cx);
    }

    /// Fetch fresh comparison data; the draft is frozen until confirmed or cancelled.
    fn review(
        &mut self,
        base: Value,
        object: Value,
        force: bool,
        latest: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy() || !crate::actions::may_apply(&self.kind, self.rules.as_deref()) {
            return;
        }
        let method = self.save_method;
        if force && method != SaveMethod::ServerSideApply {
            return;
        }
        self.reviewing = true;
        cx.notify();
        let session = self.session.clone();
        let resource = self.kind.resource.clone();
        let target = self.target.clone();
        let preparing = Bridge::global(cx).run(async move {
            let current = session
                .get_object(resource, target.namespace, target.name)
                .await?;
            let current = serde_json::to_value(current)
                .map_err(|error| beacon_kube::Error::Manifest(error.to_string()))?;
            let plan = beacon_kube::edit::Plan::review(&base, object, current, latest)?;
            let preview =
                crate::yaml_review::Preview::apply(plan.before.clone(), plan.after.clone())
                    .map_err(beacon_kube::Error::Manifest)?;
            let request = match method {
                SaveMethod::Patch => SaveRequest::Patch(plan),
                SaveMethod::ServerSideApply => SaveRequest::ServerSideApply {
                    manifest: plan.after,
                    force,
                },
            };
            Ok::<_, beacon_kube::Error>((preview, request))
        });
        self._review_task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = preparing.await;
            let _ = this.update_in(cx, |view, window, cx| {
                match result {
                    Ok(Ok((preview, request))) => {
                        let context = format!(
                            "{} · {} · {}",
                            view.session.id().display_name(),
                            view.kind.resource.kind,
                            view.target
                        );
                        let review =
                            crate::yaml_review::open(preview, context, false, force, window, cx);
                        review.update(cx, |review, _| {
                            review.confirmation_label(match method {
                                SaveMethod::Patch => "Confirm & save",
                                SaveMethod::ServerSideApply if force => "Confirm force apply",
                                SaveMethod::ServerSideApply => "Confirm & apply (SSA)",
                            });
                        });
                        cx.subscribe_in(
                            &review,
                            window,
                            move |view, _, event: &crate::yaml_review::ReviewEvent, window, cx| {
                                view.reviewing = false;
                                if matches!(event, crate::yaml_review::ReviewEvent::Confirmed(_)) {
                                    if crate::actions::may_apply(&view.kind, view.rules.as_deref())
                                    {
                                        view.send(request.clone(), window, cx);
                                    } else {
                                        view.apply = Apply::Failed(
                                            "You no longer have permission to apply this resource."
                                                .into(),
                                        );
                                    }
                                }
                                cx.notify();
                            },
                        )
                        .detach();
                    }
                    Ok(Err(error)) => {
                        view.reviewing = false;
                        view.apply = save_error(error);
                    }
                    Err(error) => {
                        view.reviewing = false;
                        view.apply = Apply::Failed(error.to_string());
                    }
                }
                cx.notify();
            });
        }));
    }

    /// Applies one object and reports what came back.
    ///
    /// Shared by the YAML tab and the Data tab so that a conflict, a refusal
    /// and a webhook's rewrite all read the same whichever one you edited in.
    fn send(&mut self, request: SaveRequest, window: &mut Window, cx: &mut Context<Self>) {
        self.apply = Apply::Running;
        cx.notify();

        let session = self.session.clone();
        let resource = self.kind.resource.clone();
        let target = self.target.clone();

        let applying = Bridge::global(cx).run(async move {
            match request {
                SaveRequest::Patch(plan) => session.save_patch(resource, plan).await,
                SaveRequest::ServerSideApply { manifest, force } => {
                    session
                        .run(
                            Operation::Apply,
                            resource,
                            target.namespace.clone(),
                            target.name.clone(),
                            Some(manifest),
                            force,
                        )
                        .await
                }
            }
        });

        self._apply_task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = applying.await;

            let _ = this.update_in(cx, |view, window, cx| {
                view.apply = match result {
                    Ok(Ok(Applied::Ok(object))) => {
                        // The watch may still hold the pre-save object. Rebuild
                        // Data from the server's full response, including
                        // defaulting and admission changes, while keeping the
                        // cached store copy slim.
                        let full = *object;
                        view.refresh(
                            Arc::new(beacon_kube::store::slim_for_resource(
                                full.clone(),
                                &view.kind.resource,
                            )),
                            view.rules.clone(),
                            cx,
                        );
                        view.yaml = Yaml::Unopened;
                        view.data = Data::Unopened;
                        view._data_load_task = None;
                        view.data_browser.modified.clear();
                        view.data_browser.deleted.clear();
                        if view.data_visible() {
                            view.populate_data(&full, window, cx);
                        } else {
                            view.load_yaml(window, cx);
                        }
                        Apply::Done
                    }
                    Ok(Ok(Applied::Conflict(conflict))) => Apply::Refused(Box::new(conflict)),
                    Ok(Err(error)) => save_error(error),
                    Err(error) => Apply::Failed(error.to_string()),
                };
                cx.notify();
            });
        }));
    }

    /// Rewrites what is in the editor in the form the pane itself produces.
    ///
    /// Useful twice over. An edited or pasted manifest comes back with block
    /// indentation instead of whatever flow style it arrived in, and because
    /// this is the same parse that `apply` does, pressing it answers "is this
    /// even valid YAML" without writing to the cluster to find out.
    pub fn format(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let yaml = self.yaml_editor.read(cx).value().to_string();

        match reformat(&yaml) {
            Ok(formatted) => {
                if formatted != yaml {
                    self.yaml_editor
                        .update(cx, |editor, cx| editor.set_value(formatted, window, cx));
                }
                // Clear a parse error this may just have fixed, but leave a
                // conflict alone: reformatting does not change the object, so
                // what the API server refused it would still refuse.
                if matches!(self.apply, Apply::Failed(_)) {
                    self.apply = Apply::Idle;
                }
            }
            Err(error) => self.apply = Apply::Failed(error),
        }

        cx.notify();
    }

    /// Data and YAML use the same reviewed save method and version checks.
    pub fn apply_data(&mut self, force: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.review_data(force, false, window, cx);
    }

    pub(super) fn review_data(
        &mut self,
        force: bool,
        latest: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy() || (self.kind.resource.kind == "Secret" && !self.revealed) {
            return;
        }
        self.sync_data_changes(cx);
        let force = if self.data_browser.deleted.is_empty() {
            force
        } else {
            self.save_method = SaveMethod::Patch;
            false
        };
        let (Some(base), Some(object)) = (self.data_baseline.clone(), self.data_draft(cx)) else {
            return;
        };
        self.review(base, object, force, latest, window, cx);
    }

    pub(super) fn data_draft(&self, cx: &App) -> Option<Value> {
        let Data::Ready(keys) = &self.data else {
            return None;
        };
        let mut object = self.data_baseline.clone()?;
        let secret = self.kind.resource.kind == "Secret";
        for &index in &self.data_browser.recent {
            let key = &keys[index];
            let Some(editor) = &key.editor else {
                continue;
            };
            let text = editor.read(cx).value().to_string();
            if Some(text.as_str()) == key.entry.text.as_deref()
                || self.data_browser.deleted.contains(&index)
            {
                continue;
            }
            let encoded = data::encode(key.entry.field, secret, &text);
            object[key.entry.field.name()][&key.entry.key] = Value::String(encoded);
        }
        for &index in &self.data_browser.deleted {
            let key = &keys[index];
            if let Some(map) = object[key.entry.field.name()].as_object_mut() {
                map.remove(&key.entry.key);
            }
        }

        Some(object)
    }

    /// Fetches the object in full and renders it as YAML.
    pub(super) fn load_yaml(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.yaml = Yaml::Loading;

        let session = self.session.clone();
        let resource = self.kind.resource.clone();
        let target = self.target.clone();

        let folding = crate::settings::store(cx)
            .read(cx)
            .preferences
            .yaml_folding(self.session.id());

        let fetching = Bridge::global(cx).run(async move {
            let object = session
                .get_object(resource, target.namespace.clone(), target.name.clone())
                .await
                .map_err(|error| error.to_string())?;

            // Serialising is not free on a large object, and it is pure CPU
            // with no reason to be on the foreground thread.
            let yaml = serde_saphyr::to_string(&object).map_err(|error| error.to_string())?;
            let folds = folding.initial_lines(&yaml);
            Ok::<_, String>((yaml, folds))
        });

        self._yaml_task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = fetching.await;

            let _ = this.update_in(cx, |view, window, cx| {
                match result {
                    Ok(Ok((yaml, folds))) => {
                        view.yaml_baseline = yaml.clone();
                        view.yaml_editor.update(cx, |editor, cx| {
                            editor.set_value(yaml, window, cx);
                            editor.set_initial_folded_lines(folds, cx);
                        });
                        view.yaml = Yaml::Ready;
                        if view.yaml_assistance.is_none() {
                            view.yaml_assistance =
                                Some(crate::yaml_assistance::YamlAssistance::new(
                                    view.session.clone(),
                                    view.kind.resource.clone(),
                                    view.yaml_editor.clone(),
                                    window,
                                    cx,
                                ));
                        }
                    }
                    Ok(Err(error)) => view.yaml = Yaml::Failed(error),
                    Err(error) => view.yaml = Yaml::Failed(error.to_string()),
                }
                cx.notify();
            });
        }));
    }

    pub(super) fn select_save_method(&mut self, method: SaveMethod, cx: &mut Context<Self>) {
        let deleting_keys = self.data_visible() && !self.data_browser.deleted.is_empty();
        if self.busy()
            || (deleting_keys && method == SaveMethod::ServerSideApply)
            || !crate::actions::may_apply(&self.kind, self.rules.as_deref())
        {
            return;
        }
        if self.save_method != method {
            self.save_method = method;
            self.apply = Apply::Idle;
            cx.notify();
        }
    }

    fn render_save_button(
        &self,
        data: bool,
        may_apply: bool,
        cx: &mut Context<Self>,
    ) -> DropdownButton {
        let running = self.busy();
        let covered = data
            && self.kind.resource.group.is_empty()
            && self.kind.resource.kind == "Secret"
            && !self.revealed;
        let blocked = running || !may_apply || covered;
        let deleting_keys = data && !self.data_browser.deleted.is_empty();
        let method = self.save_method;
        let owner = cx.weak_entity();
        DropdownButton::new(if data {
            "data-save-actions"
        } else {
            "yaml-save-actions"
        })
        .small()
        .primary()
        .disabled(blocked)
        .menu_accessibility_label(crate::i18n::text("Choose save method"))
        .button(
            Button::new(if data { "save-data" } else { "apply" })
                .label(crate::i18n::text(if self.reviewing {
                    "Reviewing…"
                } else if running {
                    "Saving…"
                } else if method == SaveMethod::ServerSideApply {
                    "Save (SSA)"
                } else {
                    "Save"
                }))
                .tooltip(crate::i18n::text(match method {
                    SaveMethod::Patch => {
                        "Review and save changed fields with resource version checks"
                    }
                    SaveMethod::ServerSideApply => {
                        "Review and apply with server-side field ownership checks"
                    }
                }))
                .disabled(blocked || (data && !self.data_changed(cx)))
                .on_click(cx.listener(move |view, _, window, cx| {
                    if data {
                        view.apply_data(false, window, cx);
                    } else {
                        view.apply(false, window, cx);
                    }
                })),
        )
        .dropdown_menu(move |menu, _, _| {
            [
                ("Patch (recommended)", SaveMethod::Patch),
                ("Server-Side Apply", SaveMethod::ServerSideApply),
            ]
            .into_iter()
            .fold(menu, |menu, (label, option)| {
                let owner = owner.clone();
                menu.item(
                    PopupMenuItem::new(crate::i18n::text(label))
                        .checked(method == option)
                        .disabled(deleting_keys && option == SaveMethod::ServerSideApply)
                        .on_click(move |_, _, cx| {
                            let _ =
                                owner.update(cx, |view, cx| view.select_save_method(option, cx));
                        }),
                )
            })
        })
    }

    pub(super) fn review_latest(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.data_visible() {
            self.review_data(false, true, window, cx);
        } else {
            self.review_yaml(false, true, window, cx);
        }
    }

    pub(super) fn render_data_bar(
        &self,
        secret: bool,
        may_apply: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let running = self.busy();
        let revealed = self.revealed;

        v_flex()
            .w_full()
            .flex_shrink_0()
            .px_3()
            .py_2()
            .gap_2()
            .items_start()
            .border_t_1()
            .border_color(cx.theme().border)
            .when(self.data_changed(cx), |bar| {
                let edited = self
                    .data_browser
                    .modified
                    .difference(&self.data_browser.deleted)
                    .count();
                bar.child(
                    div()
                        .id("data-change-summary")
                        .test_support()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(
                            crate::i18n::message(
                                "messages.edited_modified_deleted_review_before_saving",
                                &[
                                    ("edited", (edited).to_string()),
                                    ("value0", (self.data_browser.deleted.len()).to_string()),
                                ],
                            )
                            .to_string(),
                        ),
                )
            })
            .when(
                !matches!(self.apply, Apply::Idle) || self.reviewing,
                |bar| bar.child(div().w_full().child(self.render_apply_status(cx))),
            )
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .justify_end()
                    .gap_2()
                    .items_center()
                    .flex_shrink_0()
                    .children(self.usage_link("data-view-usage", cx))
                    .when(matches!(self.apply, Apply::Stale(_)), |this| {
                        this.child(
                            Button::new("review-latest-data")
                                .small()
                                .outline()
                                .label(crate::i18n::text("Review latest"))
                                .disabled(running || !may_apply || (secret && !revealed))
                                .on_click(cx.listener(|view, _, window, cx| {
                                    view.review_latest(window, cx)
                                })),
                        )
                    })
                    .when(
                        self.save_method == SaveMethod::ServerSideApply
                            && matches!(self.apply, Apply::Refused(_)),
                        |this| {
                            this.child(
                                Button::new("force-apply-data")
                                    .danger()
                                    .small()
                                    .label(crate::i18n::text("Force apply…"))
                                    .disabled(running || !may_apply || (secret && !revealed))
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.apply_data(true, window, cx)
                                    })),
                            )
                        },
                    )
                    .when(secret, |this| {
                        this.child(
                            Button::new("reveal")
                                .ghost()
                                .small()
                                .label(crate::i18n::text(if revealed { "Hide" } else { "Reveal" }))
                                .on_click(cx.listener(|view, _, window, cx| {
                                    view.revealed = !view.revealed;
                                    if view.revealed {
                                        view.open_selected_data(window, cx);
                                    } else {
                                        view.cover_data();
                                    }
                                    cx.notify();
                                })),
                        )
                    })
                    .child(self.render_save_button(true, may_apply, cx)),
            )
    }

    pub(super) fn render_yaml(&self, cx: &mut Context<Self>) -> AnyElement {
        match &self.yaml {
            Yaml::Unopened | Yaml::Loading => {
                self.notice("Fetching the object…", Tone::Progressing, cx)
            }
            Yaml::Failed(error) => self.notice(error.clone(), Tone::Critical, cx),
            Yaml::Ready => {
                let may_apply = crate::actions::may_apply(&self.kind, self.rules.as_deref());

                v_flex()
                    .size_full()
                    .min_size_0()
                    .children(self.yaml_assistance.clone())
                    .child(
                        div().flex_1().min_size_0().overflow_hidden().p_2().child(
                            Editor::new(&self.yaml_editor)
                                .readonly(!may_apply || self.busy())
                                .bordered(false)
                                .h(relative(1.)),
                        ),
                    )
                    .child(self.render_apply_bar(may_apply, cx))
                    .into_any_element()
            }
        }
    }

    /// The bar under the editor: what applying would do, and what it did.
    fn render_apply_bar(&self, may_apply: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let running = self.busy();

        v_flex()
            .w_full()
            .flex_shrink_0()
            .px_3()
            .py_2()
            .gap_2()
            .items_start()
            .border_t_1()
            .border_color(cx.theme().border)
            .when(
                !matches!(self.apply, Apply::Idle) || self.reviewing,
                |bar| bar.child(div().w_full().child(self.render_apply_status(cx))),
            )
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .justify_end()
                    .gap_2()
                    .items_center()
                    .flex_shrink_0()
                    .children(self.usage_link("yaml-view-usage", cx))
                    .when(matches!(self.apply, Apply::Stale(_)), |this| {
                        this.child(
                            Button::new("review-latest-yaml")
                                .small()
                                .outline()
                                .label(crate::i18n::text("Review latest"))
                                .disabled(running || !may_apply)
                                .on_click(cx.listener(|view, _, window, cx| {
                                    view.review_latest(window, cx)
                                })),
                        )
                    })
                    .when(
                        self.save_method == SaveMethod::ServerSideApply
                            && matches!(self.apply, Apply::Refused(_)),
                        |this| {
                            this.child(
                                Button::new("force-apply")
                                    .danger()
                                    .small()
                                    .label(crate::i18n::text("Force apply…"))
                                    .disabled(running || !may_apply)
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.apply(true, window, cx)
                                    })),
                            )
                        },
                    )
                    .child(
                        Button::new("format-yaml")
                            .ghost()
                            .small()
                            .label(crate::i18n::text("Format"))
                            .tooltip(crate::i18n::text(
                                "Rewrite it the way the pane does — comments are not kept",
                            ))
                            .disabled(!may_apply || running)
                            .on_click(cx.listener(|view, _, window, cx| view.format(window, cx))),
                    )
                    .child(self.render_save_button(false, may_apply, cx)),
            )
    }

    /// What the last apply said.
    ///
    /// A conflict gets the most room: the field list and who owns it is the
    /// whole decision, and "apply anyway" should not be taken without it.
    fn render_apply_status(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.reviewing {
            return div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(crate::i18n::text("Preparing YAML changes for review…"))
                .into_any_element();
        }
        match &self.apply {
            Apply::Idle => div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(match self.save_method {
                    SaveMethod::Patch => {
                        "Patch · Checks the resource version before saving.".to_string()
                    }
                    SaveMethod::ServerSideApply => crate::i18n::message(
                        "messages.server_side_apply_field_manager",
                        &[("value0", (beacon_kube::ops::FIELD_MANAGER).to_string())],
                    )
                    .to_string(),
                })
                .into_any_element(),
            Apply::Running => div()
                .text_xs()
                .text_color(cx.theme().tone(Tone::Progressing))
                .child(crate::i18n::text("Saving…"))
                .into_any_element(),
            Apply::Done => div()
                .text_xs()
                .text_color(cx.theme().tone(Tone::Healthy))
                .child(crate::i18n::text("Saved."))
                .into_any_element(),
            Apply::Stale(message) => div()
                .id("save-version-conflict")
                .test_support()
                .text_xs()
                .text_color(cx.theme().tone(Tone::Warning))
                .child(copyable_text(
                    "save-version-conflict-message",
                    message.clone(),
                ))
                .into_any_element(),
            Apply::Failed(error) => div()
                .text_xs()
                .text_color(cx.theme().tone(Tone::Critical))
                .child(copyable_text("apply-error", error.clone()))
                .children(crate::permissions::error_link(
                    "apply-permissions",
                    self.session.clone(),
                    error,
                    beacon_kube::rbac::Query {
                        verb: "patch".into(),
                        group: self.kind.resource.group.clone(),
                        resource: self.kind.resource.plural.clone(),
                        namespace: self.target().namespace.clone(),
                        name: Some(self.target().name.clone()),
                        ..Default::default()
                    },
                ))
                .into_any_element(),
            Apply::Refused(conflict) => {
                // Parse the edited manifest at most once per conflict render
                // (cached against the YAML text) rather than once per field.
                let edited = self.edited(cx);
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(cx.theme().tone(Tone::Warning))
                            .child(copyable_text(
                                "apply-conflict",
                                crate::i18n::message(
                                    "messages.not_applied",
                                    &[("value0", (conflict.summary()).to_string())],
                                )
                                .to_string(),
                            )),
                    )
                    .children(conflict.fields.iter().enumerate().map(|(index, field)| {
                        let mine = edited
                            .as_ref()
                            .and_then(|value| value_at_path(field, value));
                        h_flex()
                            .id(("conflict-field", index))
                            .flex_wrap()
                            .gap_2()
                            .items_baseline()
                            .text_xs()
                            .child(
                                div()
                                    .font_family("monospace")
                                    .text_color(cx.theme().foreground)
                                    .child(copyable_text("field", field.clone())),
                            )
                            .child(
                                div()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(copyable_text(
                                        "yours",
                                        match mine {
                                            Some(value) => crate::i18n::message(
                                                "messages.yours_value",
                                                &[("value", (value).to_string())],
                                            )
                                            .to_string(),
                                            None => {
                                                crate::i18n::text("yours: (removed)").to_string()
                                            }
                                        },
                                    )),
                            )
                    }))
                    .into_any_element()
            }
        }
    }

    fn edited(&self, cx: &App) -> Option<Value> {
        if self.data_visible() {
            return self.data_draft(cx);
        }
        let text = self.yaml_editor.read(cx).value();
        let mut cache = self.conflict_yaml_cache.borrow_mut();
        if let Some((cached_text, cached_value)) = cache.as_ref()
            && *cached_text == text
        {
            return cached_value.clone();
        }
        let parsed = serde_saphyr::from_str(&text).ok();
        *cache = Some((text, parsed.clone()));
        parsed
    }
}

pub(super) fn save_error(error: beacon_kube::Error) -> Apply {
    match error {
        beacon_kube::Error::EditConflict(message) => Apply::Stale(message),
        error => Apply::Failed(error.user_message()),
    }
}

pub(super) fn value_at_path(field: &str, edited: &Value) -> Option<String> {
    let found = beacon_columns::path::evaluate(field, edited);
    match found.first()? {
        Value::String(text) => Some(text.clone()),
        other => Some(other.to_string()),
    }
}

/// Reads a YAML document into the value the rest of this works with.
pub(super) fn parse(yaml: &str) -> Result<Value, String> {
    serde_saphyr::from_str(yaml).map_err(|error| {
        crate::i18n::message(
            "messages.this_is_not_valid_yaml_error",
            &[("error", (error).to_string())],
        )
        .to_string()
    })
}

/// Rewrites a YAML document by round-tripping it through that value.
///
/// What this changes is shape, not content: flow style becomes block style,
/// indentation and quoting become the serialiser's. **Key order is left as
/// written** -- something in the dependency tree turns on
/// `serde_json/preserve_order`, so the map is an `IndexMap` and formatting
/// does not shuffle a document into alphabetical order behind the user's back.
///
/// Comments and blank lines do not survive, because there is nowhere in a
/// `serde_json::Value` for them to live. That is worth being plain about, but
/// it is not a new loss: applying already sends the parsed object, so anything
/// the parse drops was never going to reach the cluster either.
pub(super) fn reformat(yaml: &str) -> Result<String, String> {
    serde_saphyr::to_string(&parse(yaml)?).map_err(|error| {
        crate::i18n::message(
            "messages.could_not_write_the_yaml_back_out_error",
            &[("error", (error).to_string())],
        )
        .to_string()
    })
}
