use super::*;

impl DetailView {
    pub(super) fn watch_argo_runs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.kind.resource.group != beacon_kube::argo::GROUP
            || self.kind.resource.kind != "CronWorkflow"
        {
            return;
        }
        let Some(kind) = self.session.discovery().kinds().iter().find(|kind| {
            kind.resource.group == beacon_kube::argo::GROUP && kind.resource.kind == "Workflow"
        }) else {
            return;
        };
        let key = WatchKey::all(kind.resource.clone())
            .in_namespace(self.target.namespace.clone())
            .with_labels(format!(
                "workflows.argoproj.io/cron-workflow={}",
                self.target.name
            ));
        self._argo_runs_task = Some(drain_into(
            cx,
            self.session.subscribe(key),
            |view, batch, _, cx| {
                view.argo_runs_listed = true;
                view.argo_runs.apply_batch(batch);
                cx.notify();
            },
            window,
        ));
    }

    pub(super) fn load_argo(&mut self, cx: &mut Context<Self>) {
        let Some(canvas) = self.argo_canvas.clone() else {
            return;
        };
        let runtime = self.kind.resource.kind == "Workflow";
        if !runtime {
            let spec = &self.object.data["spec"];
            if !crate::argo::array(spec, "/templates").any(|t| t["name"] == self.argo_template) {
                self.argo_template = spec["entrypoint"]
                    .as_str()
                    .filter(|name| {
                        crate::argo::array(spec, "/templates").any(|t| t["name"] == *name)
                    })
                    .or_else(|| {
                        crate::argo::array(spec, "/templates").find_map(|t| t["name"].as_str())
                    })
                    .unwrap_or("")
                    .to_owned();
            }
        }
        let count = self
            .object
            .data
            .pointer("/status/nodes")
            .and_then(Value::as_object)
            .map(|nodes| nodes.len());
        let context = if runtime {
            format!("workflow/{}", self.argo_scope.as_deref().unwrap_or(""))
        } else {
            format!("template/{}", self.argo_template)
        };
        canvas.update(cx, |canvas, cx| canvas.loading(count, context, cx));
        let object = self.object.clone();
        let scope = self.argo_scope.clone();
        let template = self.argo_template.clone();
        let decoding = Bridge::global(cx).run_cancellable(async move {
            let nodes = if runtime {
                beacon_kube::argo::nodes(&object.data)?
            } else {
                beacon_kube::argo::Nodes::new()
            };
            let graph = if runtime {
                crate::argo::Graph::workflow(&object, &nodes, scope.as_deref())
            } else {
                crate::argo::Graph::template(&object.data["spec"], &template)
            };
            Ok::<_, String>((Arc::new(nodes), crate::argo_canvas::Prepared::new(graph)))
        });
        self._argo_task = Some(cx.spawn(async move |this, cx| {
            let result = decoding.result().await;
            let _ = this.update(cx, |view, cx| {
                match result {
                    Ok(Ok((nodes, prepared))) => {
                        view.argo_nodes = nodes;
                        canvas.update(cx, |canvas, cx| {
                            canvas.replace(prepared, view.argo_nodes.clone(), cx);
                            if let Some(id) = view.argo_reveal.take() {
                                canvas.reveal(&id, cx);
                            }
                        });
                    }
                    Ok(Err(error)) => {
                        view.argo_nodes = Arc::default();
                        canvas.update(cx, |canvas, cx| canvas.fail(error, cx));
                    }
                    Err(error) => {
                        view.argo_nodes = Arc::default();
                        canvas.update(cx, |canvas, cx| canvas.fail(error.to_string(), cx));
                    }
                }
                if let Some(node) = view.argo_node.as_ref().and_then(WeakEntity::upgrade) {
                    node.update(cx, |node, cx| {
                        node.refresh(view.object.clone(), view.argo_nodes.clone(), cx)
                    });
                }
                cx.notify();
            });
        }));
    }

    pub(super) fn open_argo_node(
        &mut self,
        node: crate::argo::GraphNode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let node = cx.new(|cx| {
            crate::argo_node::ArgoNodeView::new(
                self.session.clone(),
                self.object.clone(),
                node,
                self.argo_nodes.clone(),
                window,
                cx,
            )
        });
        cx.subscribe_in(
            &node,
            window,
            |view, _, event: &OwnerRequested, window, cx| {
                window.close_sheet(cx);
                view.argo_node = None;
                cx.emit(OwnerRequested {
                    kind: event.kind.clone(),
                    target: event.target.clone(),
                })
            },
        )
        .detach();
        cx.subscribe_in(
            &node,
            window,
            |view, _, event: &crate::argo_node::SubgraphRequested, window, cx| {
                window.close_sheet(cx);
                view.argo_node = None;
                view.argo_scope = Some(event.0.clone());
                view.load_argo(cx);
                cx.notify();
            },
        )
        .detach();
        self.argo_node = Some(node.downgrade());
        let owner = cx.entity().downgrade();
        window.open_sheet(cx, move |sheet, window, _| {
            let owner = owner.clone();
            sheet
                .title(crate::i18n::text("Node details"))
                .size(px(560.).min(window.viewport_size().width - px(24.)))
                .resizable(true)
                .child(node.clone())
                .on_close(move |_, _, cx| {
                    let _ = owner.update(cx, |view, _| {
                        view.argo_node = None;
                    });
                })
        });
    }

    pub(super) fn render_argo_graph(&self, cx: &mut Context<Self>) -> AnyElement {
        let runtime = self.kind.resource.kind == "Workflow";
        let mut view = self
            .overview_block("argo-graph-section", cx)
            .child(self.heading(
                if runtime {
                    "Execution"
                } else {
                    "Template graph"
                },
                cx,
            ));
        if runtime && self.argo_scope.is_some() {
            view = view.child(
                Button::new("main-graph")
                    .small()
                    .ghost()
                    .icon(IconName::ChevronLeft)
                    .label(crate::i18n::text("Back to workflow"))
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.argo_scope = None;
                        view.argo_reveal = None;
                        view.load_argo(cx);
                    })),
            );
        }
        if !runtime {
            let templates: Vec<_> = crate::argo::array(&self.object.data, "/spec/templates")
                .filter_map(|t| t["name"].as_str().map(str::to_owned))
                .collect();
            let owner = cx.entity().downgrade();
            view = view.child(
                Button::new("template-selector")
                    .small()
                    .outline()
                    .label(if self.argo_template.is_empty() {
                        "No templates".into()
                    } else {
                        self.argo_template.clone()
                    })
                    .dropdown_menu(move |menu, _, _| {
                        templates.iter().fold(menu, |menu, name| {
                            let owner = owner.clone();
                            let name = name.clone();
                            menu.item(PopupMenuItem::new(name.clone()).on_click(move |_, _, cx| {
                                let _ = owner.update(cx, |view, cx| {
                                    view.argo_template = name.clone();
                                    view.argo_reveal = None;
                                    view.load_argo(cx);
                                });
                            }))
                        })
                    }),
            );
        }
        view.when_some(self.argo_canvas.clone(), |view, canvas| view.child(canvas))
            .into_any_element()
    }
}
