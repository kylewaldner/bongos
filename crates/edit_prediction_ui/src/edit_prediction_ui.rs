mod edit_prediction_button;
mod edit_prediction_context_view;

use command_palette_hooks::CommandPaletteFilter;
use edit_prediction_context_view::EditPredictionContextView;
use gpui::actions;
use language::language_settings::{AllLanguageSettings, EditPredictionProvider};
use project::DisableAiSettings;
use settings::{Settings as _, SettingsStore};
use std::any::TypeId;
use ui::{App, prelude::*};
use workspace::{SplitDirection, Workspace};

pub use edit_prediction_button::{
    EditPredictionButton, ToggleMenu, get_available_providers, set_completion_provider,
};

actions!(
    dev,
    [
        /// Opens the edit prediction context view.
        OpenEditPredictionContextView,
    ]
);

pub fn init(cx: &mut App) {
    feature_gate_predict_edits_actions(cx);

    update_command_palette_filter(cx);
    cx.observe_global::<SettingsStore>(update_command_palette_filter)
        .detach();

    cx.observe_new(move |workspace: &mut Workspace, _, _cx| {
        workspace.register_action_renderer(|div, _, _, cx| {
            div.on_action(cx.listener(
                move |workspace, _: &OpenEditPredictionContextView, window, cx| {
                    let project = workspace.project();
                    workspace.split_item(
                        SplitDirection::Right,
                        Box::new(cx.new(|cx| {
                            EditPredictionContextView::new(
                                project.clone(),
                                workspace.client(),
                                window,
                                cx,
                            )
                        })),
                        window,
                        cx,
                    );
                },
            ))
        });
    })
    .detach();
}

fn feature_gate_predict_edits_actions(cx: &mut App) {
    let all_action_types = [TypeId::of::<edit_prediction::ClearHistory>()];

    cx.observe_global::<SettingsStore>(move |cx| {
        let is_ai_disabled = DisableAiSettings::get_global(cx).disable_ai;

        CommandPaletteFilter::update_global(cx, |filter, _cx| {
            if is_ai_disabled {
                filter.hide_action_types(&all_action_types);
            }
        });
    })
    .detach();
}

/// Shows or hides the edit prediction actions in the command palette from the
/// edit prediction provider and the `disable_ai` setting.
fn update_command_palette_filter(cx: &mut App) {
    let disable_ai = DisableAiSettings::get_global(cx).disable_ai;
    let edit_prediction_provider = AllLanguageSettings::get_global(cx)
        .edit_predictions
        .provider;

    CommandPaletteFilter::update_global(cx, |filter, _| {
        use editor::actions::{
            AcceptEditPrediction, AcceptNextLineEditPrediction, AcceptNextWordEditPrediction,
            NextEditPrediction, PreviousEditPrediction, ShowEditPrediction, ToggleEditPrediction,
        };
        let edit_prediction_actions = [
            TypeId::of::<AcceptEditPrediction>(),
            TypeId::of::<AcceptNextWordEditPrediction>(),
            TypeId::of::<AcceptNextLineEditPrediction>(),
            TypeId::of::<ShowEditPrediction>(),
            TypeId::of::<NextEditPrediction>(),
            TypeId::of::<PreviousEditPrediction>(),
            TypeId::of::<ToggleEditPrediction>(),
        ];

        let skill_creator_actions = [
            TypeId::of::<zed_actions::assistant::OpenSkillCreator>(),
            TypeId::of::<zed_actions::assistant::CreateSkillFromUrl>(),
        ];

        if disable_ai {
            filter.hide_namespace("agent");
            filter.hide_namespace("agents");
            filter.hide_namespace("assistant");
            filter.hide_action_types(&skill_creator_actions);
            filter.hide_namespace("copilot");
            filter.hide_namespace("edit_prediction");
            filter.hide_action_types(&edit_prediction_actions);
        } else {
            filter.show_namespace("agent");
            filter.show_namespace("agents");
            filter.show_namespace("assistant");
            filter.show_action_types(skill_creator_actions.iter());
            match edit_prediction_provider {
                EditPredictionProvider::None => {
                    filter.hide_namespace("edit_prediction");
                    filter.hide_namespace("copilot");
                    filter.hide_action_types(&edit_prediction_actions);
                }
                EditPredictionProvider::Copilot => {
                    filter.show_namespace("edit_prediction");
                    filter.show_namespace("copilot");
                    filter.show_action_types(edit_prediction_actions.iter());
                }
                EditPredictionProvider::Codestral
                | EditPredictionProvider::Ollama
                | EditPredictionProvider::OpenAiCompatibleApi
                | EditPredictionProvider::Mercury => {
                    filter.show_namespace("edit_prediction");
                    filter.hide_namespace("copilot");
                    filter.show_action_types(edit_prediction_actions.iter());
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{BorrowAppContext, TestAppContext};
    use language::language_settings::EditPredictionProvider;

    fn init_filter_test(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            command_palette_hooks::init(cx);
            DisableAiSettings::register(cx);
            AllLanguageSettings::register(cx);
        });
    }

    fn set_provider_and_disable_ai(
        provider: EditPredictionProvider,
        disable_ai: bool,
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            cx.update_global::<SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |content| {
                    content
                        .project
                        .all_languages
                        .edit_predictions
                        .get_or_insert_default()
                        .provider = Some(provider);
                    content.project.disable_ai = Some(disable_ai.into());
                });
            });
            update_command_palette_filter(cx);
        });
    }

    #[gpui::test]
    fn edit_prediction_actions_follow_the_provider(cx: &mut TestAppContext) {
        init_filter_test(cx);

        set_provider_and_disable_ai(EditPredictionProvider::Copilot, false, cx);
        cx.update(|cx| {
            let filter = CommandPaletteFilter::try_global(cx).unwrap();
            assert!(!filter.is_hidden(&editor::actions::AcceptEditPrediction));
            assert!(!filter.is_hidden(&editor::actions::ToggleEditPrediction));
            assert!(!filter.is_hidden(&copilot::SignIn));
        });

        set_provider_and_disable_ai(EditPredictionProvider::None, false, cx);
        cx.update(|cx| {
            let filter = CommandPaletteFilter::try_global(cx).unwrap();
            assert!(filter.is_hidden(&editor::actions::AcceptEditPrediction));
            assert!(filter.is_hidden(&editor::actions::ToggleEditPrediction));
            assert!(filter.is_hidden(&copilot::SignIn));
        });
    }

    #[gpui::test]
    fn disable_ai_hides_the_edit_prediction_and_copilot_namespaces(cx: &mut TestAppContext) {
        init_filter_test(cx);

        set_provider_and_disable_ai(EditPredictionProvider::Copilot, false, cx);
        cx.update(|cx| {
            let filter = CommandPaletteFilter::try_global(cx).unwrap();
            assert!(!filter.is_hidden(&editor::actions::AcceptEditPrediction));
            assert!(!filter.is_hidden(&edit_prediction::ClearHistory));
            assert!(!filter.is_hidden(&copilot::SignIn));
        });

        set_provider_and_disable_ai(EditPredictionProvider::Copilot, true, cx);
        cx.update(|cx| {
            let filter = CommandPaletteFilter::try_global(cx).unwrap();
            assert!(filter.is_hidden(&editor::actions::AcceptEditPrediction));
            assert!(filter.is_hidden(&edit_prediction::ClearHistory));
            assert!(filter.is_hidden(&copilot::SignIn));
        });
    }

    #[gpui::test]
    fn disable_ai_hides_the_skill_creator_actions(cx: &mut TestAppContext) {
        init_filter_test(cx);

        set_provider_and_disable_ai(EditPredictionProvider::None, false, cx);
        cx.update(|cx| {
            let filter = CommandPaletteFilter::try_global(cx).unwrap();
            assert!(!filter.is_hidden(&zed_actions::assistant::OpenSkillCreator));
            assert!(!filter.is_hidden(&zed_actions::assistant::CreateSkillFromUrl));
        });

        set_provider_and_disable_ai(EditPredictionProvider::None, true, cx);
        cx.update(|cx| {
            let filter = CommandPaletteFilter::try_global(cx).unwrap();
            assert!(filter.is_hidden(&zed_actions::assistant::OpenSkillCreator));
            assert!(filter.is_hidden(&zed_actions::assistant::CreateSkillFromUrl));
        });
    }
}
