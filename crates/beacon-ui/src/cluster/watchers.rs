//! Watch subscriptions, RBAC rule loading, metrics polling, and clock lifecycle.
use super::*;

impl ClusterView {
    /// Asks what this user may do in the active scope.
    ///
    /// For single-namespace and cluster-scoped views, queries that exact scope.
    /// For namespaced resources across multiple selected namespaces, unions the
    /// rules across those namespaces; across "All namespaces", keeps table-level
    /// actions permissive so tenants with namespace `RoleBinding`s are not
    /// locked out, while [`open_detail`] checks the opened object's exact
    /// namespace.
    pub(super) fn load_rules(&mut self, window: &Window, cx: &mut Context<Self>) {
        let session = self.session.clone();
        let namespaced_kind = self.kind.as_ref().is_none_or(|kind| kind.namespaced);
        let single_namespace = self.only_namespace();
        let multi_namespaces: Vec<String> = if namespaced_kind && self.scoped_to.len() > 1 {
            self.scoped_to.iter().cloned().collect()
        } else {
            Vec::new()
        };
        let all_namespaces_for_namespaced = namespaced_kind && self.scoped_to.is_empty();
        self.rules = None;

        if all_namespaces_for_namespaced {
            self.rules = Some(Arc::new(Rules::incomplete()));
            self._rules = None;
            self.refresh_detail(cx);
            cx.notify();
            return;
        }

        let asking = Bridge::global(cx).run(async move {
            if !multi_namespaces.is_empty() {
                use futures::stream::{self, StreamExt as _};
                let sets: Vec<Arc<Rules>> = stream::iter(multi_namespaces)
                    .map(|ns| {
                        let session = session.clone();
                        async move { session.rules(Some(ns)).await }
                    })
                    .buffer_unordered(4)
                    .collect()
                    .await;
                Arc::new(Rules::union(sets.iter().map(Arc::as_ref)))
            } else {
                session.rules(single_namespace).await
            }
        });

        self._rules = Some(cx.spawn_in(window, async move |this, cx| {
            let Ok(rules) = asking.await else { return };
            let _ = this.update(cx, |view, cx| {
                view.rules = Some(rules);
                view.refresh_detail(cx);
                cx.notify();
            });
        }));
    }

    /// (Re)starts the watch for the current kind and namespace.
    ///
    /// Dropping the previous task drops its subscription, which is what
    /// releases the old watch -- there is no separate unsubscribe to forget.
    pub(super) fn watch_objects(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(kind) = self.kind.clone() else {
            return;
        };

        let columns = self.columns(&kind, None);
        let layout = self.resource_preferences(cx).columns;
        let scopes = self.watch_scopes(&kind);
        self.table.update(cx, |state, cx| {
            state.delegate_mut().reset(columns);
            state.delegate_mut().expect_scopes(&scopes);
            state.delegate_mut().apply_layout(layout);
            // The table lays its columns out once and caches the result, so a
            // different set of them is not visible until it is told to look
            // again. Without this the header keeps the previous kind's shape
            // and the extra columns simply do not appear.
            state.refresh(cx);
            // Without this, scrolling halfway down one list and switching to a
            // shorter one lands on a blank stretch of table.
            state.scroll_to_row(0, cx);
            cx.notify();
        });

        // Replaced wholesale: dropping the old tasks drops the old
        // subscriptions, which is what releases watches on namespaces that are
        // no longer on screen.
        self._objects = scopes
            .into_iter()
            .map(|namespace| {
                let key = WatchKey::all(kind.resource.clone()).in_namespace(namespace.clone());
                let subscription = self.session.subscribe(key);

                drain_into(
                    cx,
                    subscription,
                    move |view, batch, window, cx| {
                        let namespace = namespace.clone();
                        let listed = batch.iter().any(|delta| matches!(delta, Delta::Reset(_)));
                        view.table.update(cx, |state, cx| {
                            state.delegate_mut().apply_from(namespace.as_deref(), batch);
                            state.delegate_mut().resolve_pod_owners(cx);
                            cx.notify();
                        });
                        view.refresh_detail(cx);
                        view.reveal_pending(listed, window, cx);
                        // The toolbar count and Secret type choices read the
                        // same store, so they must follow each watch batch.
                        cx.notify();
                    },
                    window,
                )
            })
            .collect();
    }

    /// Asks the cluster for the kind's own printer columns, and applies them if
    /// it has any.
    pub(super) fn load_columns(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(kind) = self.kind.clone() else {
            return;
        };

        let wanted = kind.gvk();
        let session = self.session.clone();
        let resource = kind.resource.clone();
        let fetching =
            Bridge::global(cx).run(async move { session.printer_columns(resource).await });

        self._columns = Some(cx.spawn_in(window, async move |this, cx| {
            let Ok(Some(printer_columns)) = fetching.await else {
                return;
            };

            let _ = this.update(cx, |view, cx| {
                // The user may have moved on while this was in flight.
                let Some(kind) = view.kind.clone().filter(|kind| kind.gvk() == wanted) else {
                    return;
                };

                let columns = view.columns(&kind, Some(&printer_columns));
                view.table.update(cx, |state, cx| {
                    state.delegate_mut().set_columns(columns);
                    state.refresh(cx);
                    cx.notify();
                });
            });
        }));
    }

    /// The namespace to watch in: none at all for a cluster-scoped kind, which
    /// is also what stops its table growing a Namespace column it can never
    /// fill.
    /// The watches one kind needs, one entry each.
    ///
    /// `None` is a cluster-wide watch, and is the only option for a
    /// cluster-scoped kind. Several namespaces are several watches rather than
    /// one cluster-wide watch filtered down, because multi-select exists
    /// largely for people whose RBAC is namespaced: a cluster-wide list would
    /// be refused outright for exactly those users.
    fn watch_scopes(&self, kind: &Kind) -> Vec<Option<String>> {
        if !kind.namespaced || self.scoped_to.is_empty() {
            return vec![None];
        }
        self.scoped_to.iter().cloned().map(Some).collect()
    }

    /// The one namespace everything is scoped to, if there is exactly one.
    ///
    /// The requests that take a single namespace -- the permission preflight,
    /// the Helm listing -- use this and fall back to cluster-wide, which is
    /// what they already did for "All namespaces".
    pub(super) fn only_namespace(&self) -> Option<String> {
        match self.scoped_to.len() {
            1 => self.scoped_to.iter().next().cloned(),
            _ => None,
        }
    }

    fn columns(&self, kind: &Kind, printer_columns: Option<&serde_json::Value>) -> ColumnSet {
        // The Namespace column earns its place as soon as the rows can come
        // from more than one.
        let mixed = kind.namespaced && self.scoped_to.len() != 1;
        let mut columns = ColumnSet::resolve(
            &kind.resource.group,
            &kind.resource.kind,
            mixed,
            printer_columns,
        );
        if self.is_eks && kind.resource.group.is_empty() && kind.resource.kind == "Node" {
            beacon_columns::node::add_node_group(&mut columns);
        }
        columns
    }

    /// Follows the session's health. `tokio::sync::watch` is a plain channel
    /// with no I/O of its own, so it can be polled on this thread.
    pub(super) fn watch_health(&mut self, window: &Window, cx: &mut Context<Self>) {
        let mut health = self.session.health();
        self._health = cx.spawn_in(window, async move |this, cx| {
            loop {
                let current = health.borrow_and_update().clone();
                let updated = this.update(cx, |view, cx| {
                    if view.health != current {
                        // Each watch reports its own listing progress. A
                        // failure in another watch must not finish this list.
                        view.health = current;
                        cx.notify();
                    }
                });
                if updated.is_err() || health.changed().await.is_err() {
                    break;
                }
            }
        });
    }

    pub(super) fn watch_namespaces(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let subscription = self
            .session
            .subscribe(WatchKey::all(resources::namespace()));

        self._namespaces = drain_into(
            cx,
            subscription,
            |view, batch, _window, cx| {
                let forbidden = batch.iter().any(|delta| {
                    matches!(delta, beacon_kube::Delta::Error(msg) if msg.contains("(HTTP 403)"))
                });
                if forbidden {
                    view.namespace_list_denied = true;
                    view.manual_namespaces
                        .extend(view.scoped_to.iter().cloned());
                    // Stop the forbidden cluster-wide watch so multi-tenant
                    // sessions do not stay Degraded or retry 403 forever.
                    view._namespaces = Task::ready(());
                    view.refresh_namespace_names();
                    cx.notify();
                    return;
                }
                if view.namespaces.apply_batch(batch) && view.refresh_namespace_names() {
                    cx.notify();
                }
            },
            window,
        );
    }

    fn desired_metrics_scope(&self) -> Option<beacon_kube::MetricsScope> {
        if !self.visible
            || self.mode != Mode::Objects
            || matches!(
                self.session.connection_options().metrics,
                beacon_kube::connection::MetricsSource::Disabled
            )
        {
            return None;
        }
        let kind = self.kind.as_ref()?;
        if !kind.resource.group.is_empty() {
            return None;
        }
        match kind.resource.kind.as_str() {
            "Pod" => Some(beacon_kube::MetricsScope::Pods(self.only_namespace())),
            "Node" => Some(beacon_kube::MetricsScope::Nodes),
            _ => None,
        }
    }

    pub(super) fn sync_timers(&mut self, window: &Window, cx: &mut Context<Self>) {
        let should_tick = self.visible && self.mode == Mode::Objects && self.kind.is_some();
        if should_tick != self.clock_active {
            self.clock_active = should_tick;
            if should_tick {
                self.start_clock(cx);
            } else {
                self._clock = Task::ready(());
            }
        }

        let desired_metrics = self.desired_metrics_scope();
        if desired_metrics != self.metrics_scope {
            self.metrics_scope = desired_metrics.clone();
            match desired_metrics {
                Some(scope) => self.watch_metrics(scope, window, cx),
                None => self._metrics = Task::ready(()),
            }
        }
    }

    /// Re-reads CPU and memory on a timer.
    ///
    /// Usage is the one thing here that is only interesting when it is
    /// current, so it is polled rather than watched -- metrics-server has no
    /// watch endpoint to use even if we wanted one.
    fn watch_metrics(
        &mut self,
        scope: beacon_kube::MetricsScope,
        _window: &Window,
        cx: &mut Context<Self>,
    ) {
        let session = self.session.clone();

        self._metrics = cx.spawn(async move |this, cx| {
            loop {
                let reading = cx.update(|cx| {
                    let session = session.clone();
                    let scope = scope.clone();
                    Bridge::global(cx).run(async move { session.metrics_for(Some(scope)).await })
                });

                if let Ok(metrics) = reading.await {
                    let updated = this.update(cx, |view, cx| {
                        view.table.update(cx, |state, cx| {
                            if state.delegate_mut().set_metrics(metrics) {
                                cx.notify();
                            }
                        });
                    });
                    if updated.is_err() {
                        return;
                    }
                }

                cx.background_executor().timer(METRICS_INTERVAL).await;
            }
        });
    }

    fn start_clock(&mut self, cx: &mut Context<Self>) {
        self._clock = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(CLOCK).await;
                let updated = this.update(cx, |view, cx| {
                    view.table.update(cx, |state, cx| {
                        state.delegate_mut().tick();
                        cx.notify();
                    });
                });
                if updated.is_err() {
                    break;
                }
            }
        });
    }

    /// Keeps the picker's list in step with the namespaces the cluster has.
    ///
    /// Returns whether it changed, so that a namespace merely being updated --
    /// a label edit, a status tick -- does not repaint a menu the user has
    /// open.
    pub(super) fn refresh_namespace_names(&mut self) -> bool {
        let mut names: BTreeSet<String> = self
            .namespaces
            .iter()
            .map(|(key, _)| key.name.clone())
            .collect();
        names.extend(self.manual_namespaces.iter().cloned());
        let names: Vec<SharedString> = names.into_iter().map(SharedString::from).collect();

        if names == self.namespace_names {
            return false;
        }
        self.namespace_names = names;
        true
    }
}
