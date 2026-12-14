//! Helm releases list loading and rendering.
use super::*;

impl ClusterView {
    pub(super) fn load_releases(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.releases = Releases::Loading;
        let session = self.session.clone();
        let namespace = self.only_namespace();
        let listing = Bridge::global(cx).run(async move { session.helm_releases(namespace).await });

        self._releases = Some(cx.spawn_in(window, async move |this, cx| {
            let result = listing.await;
            let _ = this.update(cx, |view, cx| {
                view.releases = match result {
                    Ok(Ok(releases)) => Releases::Ready(releases),
                    Ok(Err(error)) => Releases::Failed(error.to_string()),
                    Err(error) => Releases::Failed(error.to_string()),
                };
                cx.notify();
            });
        }));
    }

    pub(super) fn render_releases(&self, cx: &mut Context<Self>) -> AnyElement {
        let rows: AnyElement = match &self.releases {
            Releases::Unopened | Releases::Loading => self.waiting("Reading releases…", cx),
            Releases::Failed(error) => self.notice(error.clone(), cx),
            Releases::Ready(releases) if releases.is_empty() => {
                self.notice("No Helm releases in this scope.", cx)
            }
            Releases::Ready(releases) => div()
                .id("releases")
                .size_full()
                .overflow_y_scrollbar()
                .child(v_flex().w_full().children(releases.iter().map(|release| {
                    let tone = if release.status == "deployed" {
                        Tone::Healthy
                    } else if release.status.starts_with("pending") {
                        Tone::Progressing
                    } else {
                        Tone::Warning
                    };

                    h_flex()
                        .id(format!(
                            "helm-release-{}-{}",
                            release.namespace, release.name
                        ))
                        .test_support()
                        .w_full()
                        .px_3()
                        .py_2()
                        .gap_3()
                        .items_center()
                        .border_b_1()
                        .border_color(cx.theme().border)
                        .text_sm()
                        .cursor_pointer()
                        .hover(|row| row.bg(cx.theme().muted.opacity(0.5)))
                        .on_click({
                            let session = self.session.clone();
                            let release = release.clone();
                            move |_, window, cx| {
                                crate::helm_details::open(
                                    session.clone(),
                                    (&release).into(),
                                    window,
                                    cx,
                                )
                            }
                        })
                        .child(div().w(px(220.)).truncate().child(release.name.clone()))
                        .child(
                            div()
                                .w(px(160.))
                                .truncate()
                                .text_color(cx.theme().muted_foreground)
                                .child(release.namespace.clone()),
                        )
                        .child(
                            div()
                                .w(px(110.))
                                .text_color(cx.theme().tone(tone))
                                .child(crate::i18n::text(&release.status)),
                        )
                        .child(
                            div()
                                .w(px(80.))
                                .text_color(cx.theme().muted_foreground)
                                .child(format!("rev {}", release.revision)),
                        )
                        .child(div().flex_1().truncate().child(release.chart.clone()))
                        .child(
                            div()
                                .w(px(120.))
                                .truncate()
                                .text_color(cx.theme().muted_foreground)
                                .child(release.app_version.clone()),
                        )
                })))
                .into_any_element(),
        };

        v_flex()
            .size_full()
            .min_size_0()
            .child(
                h_flex()
                    .px_3()
                    .py_2()
                    .justify_between()
                    .items_center()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(crate::i18n::text("Helm releases"))
                    .child(
                        Button::new("helm-install-chart")
                            .small()
                            .primary()
                            .icon(IconName::Plus)
                            .label(crate::i18n::text("Install chart"))
                            .on_click(cx.listener(|view, _, window, cx| {
                                let origin = window.window_handle();
                                let weak = cx.entity().downgrade();
                                crate::helm_details::install(
                                    view.session.clone(),
                                    view.only_namespace().unwrap_or_else(|| "default".into()),
                                    window,
                                    cx,
                                    move |cx| {
                                        let _ = origin.update(cx, |_, window, cx| {
                                            let _ = weak.update(cx, |view, cx| {
                                                view.load_releases(window, cx)
                                            });
                                        });
                                    },
                                );
                            })),
                    ),
            )
            .child(div().flex_1().min_size_0().child(rows))
            .into_any_element()
    }
}
