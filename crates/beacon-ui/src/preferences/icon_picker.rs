use super::*;
use crate::app_icon::{self, Choice};
use crate::i18n::text;

impl PreferencesView {
    pub(super) fn icon_picker(&self, editor: &ThemeEditor, cx: &Context<Self>) -> AnyElement {
        let choices = [
            (Choice::Original, "Original"),
            (Choice::Dusk, "Dusk"),
            (Choice::Tide, "Tide"),
            (Choice::Sunrise, "Sunrise"),
            (Choice::Custom, "Custom"),
        ]
        .into_iter()
        .filter_map(|(choice, label)| {
            let image = editor.app_icon.preview(choice)?;
            let selected = editor.app_icon.selected == choice;
            Some(
                Button::new(format!("app-icon-{label}"))
                    .outline()
                    .selected(selected)
                    .toggled(selected)
                    .disabled(editor.importing_icon)
                    .accessibility_label(text(label))
                    .tooltip(text(label))
                    .h_auto()
                    .p_1p5()
                    .rounded_lg()
                    .border_color(if selected {
                        cx.theme().primary
                    } else {
                        cx.theme().border
                    })
                    .child(img(image).size(px(44.)))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if let Page::Application(editor) = &mut view.page
                            && editor.app_icon.selected != choice
                        {
                            editor.app_icon.selected = choice;
                            view.dirty = true;
                            view.message = None;
                            cx.notify();
                        }
                    })),
            )
        });
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .w_full()
                    .justify_between()
                    .child(heading("App icon"))
                    .child(
                        Button::new("import-app-icon")
                            .small()
                            .outline()
                            .disabled(editor.importing_icon)
                            .icon(IconName::Upload)
                            .label(text("Choose image…"))
                            .tooltip(text(app_icon::INVALID))
                            .on_click(
                                cx.listener(|view, _, window, cx| view.choose_app_icon(window, cx)),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .gap_2()
                    .children(choices)
                    .when(editor.app_icon.preview(Choice::Custom).is_some(), |row| {
                        row.child(
                            Button::new("remove-app-icon")
                                .small()
                                .ghost()
                                .disabled(editor.importing_icon)
                                .icon(IconName::Trash)
                                .tooltip(text("Remove custom icon"))
                                .accessibility_label(text("Remove custom icon"))
                                .on_click(cx.listener(|view, _, _, cx| {
                                    if let Page::Application(editor) = &mut view.page {
                                        editor.app_icon.clear_custom();
                                        view.message = None;
                                        view.dirty = true;
                                        cx.notify();
                                    }
                                })),
                        )
                    }),
            )
            .into_any_element()
    }

    fn choose_app_icon(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Page::Application(editor) = &mut self.page else {
            return;
        };
        editor.importing_icon = true;
        cx.notify();
        let choosing = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(text("Choose image…")),
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = match choosing.await {
                Ok(Ok(Some(mut paths))) if !paths.is_empty() => {
                    let path = paths.remove(0);
                    Some(
                        cx.background_executor()
                            .spawn(async move { app_icon::import(&path) })
                            .await,
                    )
                }
                Ok(Err(_)) => Some(Err("Could not open the image picker.")),
                _ => None,
            };
            let _ = this.update(cx, |view, cx| {
                let Page::Application(editor) = &mut view.page else {
                    return;
                };
                editor.importing_icon = false;
                match result {
                    Some(Ok(image)) => {
                        editor.app_icon.set_custom(image);
                        view.dirty = true;
                        view.message = None;
                    }
                    Some(Err(error)) => view.message = Some((true, text(error).to_string())),
                    None => {}
                }
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(all(test, feature = "ui-tests"))]
#[::core::prelude::v1::test]
fn app_icon_picker_previews_before_save_and_keeps_a_local_copy() {
    use crate::feature_test_support::{self as support, OpenTestWindow as _};
    use gpui_kit::test::TestWindowExt as _;

    let directory = tempfile::tempdir().unwrap();
    let cx = &mut support::context();
    support::workspace(cx, directory.path());
    let (handle, view) = cx.open_test_window(|cx| {
        gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
            support::set_view_retention(window, false);
            cx.new(|cx| PreferencesView::new(None, window, cx))
        })
    });
    let click = |cx: &mut TestAppContext, id: &'static str| {
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click(id, cx);
        })
        .unwrap();
        cx.run_until_parked();
    };
    let selected = |cx: &TestAppContext| {
        cx.read(|cx| settings::store(cx).read(cx).preferences.app_icon.selected)
    };
    click(cx, "app-icon-Dusk");
    assert_eq!(selected(cx), Choice::Original);
    click(cx, "save-preferences");
    assert_eq!(selected(cx), Choice::Dusk);
    click(cx, "import-app-icon");
    cx.simulate_path_prompt_response(|_| None);
    cx.run_until_parked();
    assert!(!view.read_with(cx, |view, _| view.dirty));

    let source = directory.path().join("user.png");
    std::fs::write(
        &source,
        include_bytes!("../../../../assets/app-icon/icon-64.png"),
    )
    .unwrap();
    click(cx, "import-app-icon");
    cx.simulate_path_prompt_response(|_| Some(vec![source.clone()]));
    cx.run_until_parked();
    assert!(view.read_with(cx, |view, _| view.dirty));
    assert_eq!(selected(cx), Choice::Dusk);
    std::fs::remove_file(source).unwrap();
    click(cx, "save-preferences");
    assert_eq!(selected(cx), Choice::Custom);
    let saved = std::fs::read(directory.path().join("settings.json")).unwrap();
    let mut restored: settings::Preferences = serde_json::from_slice(&saved).unwrap();
    restored.app_icon.restore(directory.path());
    assert_eq!(restored.app_icon.selected, Choice::Custom);
    click(cx, "app-icon-Original");
    click(cx, "save-preferences");
    assert_eq!(selected(cx), Choice::Original);
    click(cx, "app-icon-Custom");
    click(cx, "save-preferences");
    assert_eq!(selected(cx), Choice::Custom);
    click(cx, "remove-app-icon");
    assert_eq!(selected(cx), Choice::Custom);
    click(cx, "save-preferences");
    assert_eq!(selected(cx), Choice::Original);
    assert_eq!(
        std::fs::read_dir(directory.path().join("icons"))
            .unwrap()
            .count(),
        0
    );
}
