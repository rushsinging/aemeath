use super::build_model_dialog_options;

fn model(provider: &str, name: &str) -> sdk::ModelSummary {
    sdk::ModelSummary {
        provider: provider.to_string(),
        id: format!("{provider}-id"),
        name: name.to_string(),
        context_window: 200_000,
        max_tokens: 8_000,
    }
}

fn model_with_id(provider: &str, id: &str, name: &str) -> sdk::ModelSummary {
    sdk::ModelSummary {
        provider: provider.to_string(),
        id: id.to_string(),
        name: name.to_string(),
        context_window: 200_000,
        max_tokens: 8_000,
    }
}

#[test]
fn test_build_model_dialog_options_empty_yields_no_options() {
    let (options, keys) = build_model_dialog_options(&[], "anthropic/claude", None);
    assert!(options.is_empty());
    assert!(keys.is_empty());
}

#[test]
fn test_build_model_dialog_options_multiple_with_marker() {
    let models = vec![model("anthropic", "claude"), model("openai", "gpt")];
    let (options, keys) = build_model_dialog_options(&models, "anthropic/claude", None);
    assert_eq!(keys, vec!["anthropic/anthropic-id", "openai/openai-id"]);
    assert!(options[0].contains("anthropic/claude ctx:200k max:8k ←"));
    assert!(options[1].contains("openai/gpt ctx:200k max:8k"));
    assert!(!options[1].contains('←'));
}

#[test]
fn test_build_model_dialog_options_empty_name_falls_back_to_id() {
    let models = vec![model("ollama", "")];
    let (options, keys) = build_model_dialog_options(&models, "", None);
    assert_eq!(keys, vec!["ollama/ollama-id"]);
    assert!(options[0].contains("ollama/ollama-id"));
}

#[test]
fn test_build_model_dialog_options_duplicate_display_names_show_distinct_ids_and_single_marker() {
    let models = vec![
        model_with_id("local", "model-a", "Shared"),
        model_with_id("local", "model-b", "Shared"),
    ];
    let bound = ("local".to_string(), "model-b".to_string());

    let (options, keys) = build_model_dialog_options(&models, "local/Shared", Some(&bound));

    assert_eq!(keys, vec!["local/model-a", "local/model-b"]);
    assert!(
        options[0].contains("local/Shared (id: model-a) ctx:200k max:8k"),
        "{options:?}"
    );
    assert!(
        options[1].contains("local/Shared (id: model-b) ctx:200k max:8k ←"),
        "{options:?}"
    );
    assert_eq!(
        options.iter().filter(|option| option.contains('←')).count(),
        1,
        "重名模型只能有一个当前标志: {options:?}"
    );

    let (options_without_bound, _) = build_model_dialog_options(&models, "local/Shared", None);
    assert_eq!(
        options_without_bound
            .iter()
            .filter(|option| option.contains('←'))
            .count(),
        1,
        "无稳定绑定时也不能给重名项同时标当前: {options_without_bound:?}"
    );
}

#[test]
fn test_build_model_dialog_options_exact_id_wins_over_another_display_name_marker() {
    let models = vec![
        model_with_id("local", "shared", "Display A"),
        model_with_id("local", "model-b", "shared"),
    ];

    let (options, keys) = build_model_dialog_options(&models, "local/shared", None);

    assert_eq!(keys, vec!["local/shared", "local/model-b"]);
    assert!(
        options[0].contains("local/Display A ctx:200k max:8k ←"),
        "精确 ID 应优先标记 id=shared 的模型: {options:?}"
    );
    assert!(
        !options[1].contains('←'),
        "显示名恰为另一条 ID 时不得同时标记: {options:?}"
    );
}
