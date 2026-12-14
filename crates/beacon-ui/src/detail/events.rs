use super::*;

impl DetailView {
    /// Follows everything the cluster says about this object.
    pub(super) fn watch_events(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(uid) = self.object.metadata.uid.clone() else {
            // Without a UID there is nothing to key on, and matching by name
            // would show events about whatever held the name before.
            return;
        };

        let key = WatchKey::events_about(&uid, self.target.namespace.clone());
        let subscription = self.session.subscribe(key);

        self._events_task = Some(drain_into(
            cx,
            subscription,
            |view, batch, _window, cx| {
                view.events_listed = true;
                if view.events.apply_batch(batch) {
                    cx.notify();
                }
            },
            window,
        ));
    }

    pub(super) fn render_events(&self, cx: &mut Context<Self>) -> AnyElement {
        if !self.events_listed {
            return self.notice("Looking for events…", Tone::Progressing, cx);
        }

        let mut events: Vec<(Option<Timestamp>, EventSummary)> = self
            .events
            .iter()
            .map(|(_, object)| {
                let summary = EventSummary::read(&object.data, self.now);
                (
                    object.metadata.creation_timestamp.as_ref().map(|at| at.0),
                    summary,
                )
            })
            .collect();

        if events.is_empty() {
            // Kubernetes drops events after an hour by default, so this is the
            // ordinary state for a healthy object rather than a failure.
            return self.notice(
                "No events. Kubernetes keeps them for about an hour.",
                Tone::Unknown,
                cx,
            );
        }

        // Most recent first, which is the order somebody diagnosing reads in.
        events.sort_by(|(left, _), (right, _)| right.cmp(left));

        div()
            .id("events")
            .size_full()
            .overflow_y_scrollbar()
            .child(
                v_flex()
                    .p_3()
                    .gap_2()
                    .w_full()
                    .children(events.into_iter().enumerate().map(|(index, (_, event))| {
                        let tone = if event.is_warning() {
                            Tone::Warning
                        } else {
                            Tone::Unknown
                        };

                        v_flex()
                            .id(("event", index))
                            .w_full()
                            .gap_0p5()
                            .child(
                                h_flex()
                                    .flex_wrap()
                                    .gap_2()
                                    .items_baseline()
                                    .text_xs()
                                    .child(
                                        div()
                                            .text_color(cx.theme().tone(tone))
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(copyable_text("event-reason", event.reason)),
                                    )
                                    .child(
                                        div().text_color(cx.theme().muted_foreground).child(
                                            crate::i18n::message(
                                                "messages.ago",
                                                &[("value0", (event.last_seen).to_string())],
                                            )
                                            .to_string(),
                                        ),
                                    )
                                    .when(event.count > 1, |this| {
                                        this.child(
                                            div()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(format!("×{}", event.count)),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .child(copyable_text("event-message", event.message)),
                            )
                    })),
            )
            .into_any_element()
    }
}
