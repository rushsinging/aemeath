use serde_json::Value;

#[test]
fn wire_components_document_exposes_only_pure_wire_contracts() {
    let document = sdk::wire::components_document();
    let schemas = document["$defs"]
        .as_object()
        .expect("$defs must be an object");

    assert_eq!(
        document["$schema"],
        "https://json-schema.org/draft/2020-12/schema"
    );
    assert!(schemas.contains_key("InteractionRequest"));
    assert!(schemas.contains_key("ConfigUpdateData"));
    assert!(schemas.contains_key("ConfigView"));
    assert!(schemas.contains_key("MarkdownSpacingModeView"));
    assert!(schemas.contains_key("ElementSpacingView"));
    assert!(schemas.contains_key("MarkdownSpacingOverridesView"));
    assert!(schemas.contains_key("ProjectContext"));
    assert!(schemas.contains_key("ModelSummary"));
    assert!(schemas.contains_key("ReflectionHistoryView"));
    assert!(schemas.contains_key("ChatEventContext"));
    assert!(schemas.contains_key("SessionItemList"));
    assert!(schemas.contains_key("SessionItem"));
    assert!(schemas.contains_key("ChatMessage"));
    assert!(schemas.contains_key("WorkspaceContextView"));
    assert!(schemas.contains_key("SessionResumeFailureKind"));
    assert!(!schemas.contains_key("AgentClient"));
    assert!(!schemas.contains_key("ChatStream"));
}

#[test]
fn wire_components_document_contains_no_transport_operations() {
    let document = sdk::wire::components_document();

    assert!(document.get("paths").is_none());
    assert!(document.get("servers").is_none());
    assert!(document.get("openapi").is_none());
}

#[test]
fn wire_components_document_preserves_interaction_and_run_control_references() {
    let document = sdk::wire::components_document();
    let schemas = document["$defs"]
        .as_object()
        .expect("$defs must be an object");

    assert_eq!(
        schemas["InteractionRequest"]["properties"]["id"]["$ref"],
        "#/$defs/InteractionRequestId"
    );
    assert_eq!(
        schemas["InteractionRequest"]["properties"]["run_id"]["$ref"],
        "#/$defs/RunId"
    );
    assert_eq!(
        schemas["ControlDeadline"]["properties"]["unix_millis"]["type"],
        "integer"
    );
    assert_eq!(
        schemas["InteractionRequestBody"]["oneOf"]
            .as_array()
            .map(Vec::len),
        Some(2)
    );

    let _: &Value = &document;
}

#[test]
fn wire_components_user_question_exposes_input_constraints_as_optional_wire_fields() {
    let document = sdk::wire::components_document();
    let question = &document["$defs"]["UserQuestion"];
    let required = question["required"]
        .as_array()
        .expect("UserQuestion.required must be an array")
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>();

    assert_eq!(
        question["properties"]["allow_free_input"]["type"],
        "boolean"
    );
    assert_eq!(question["properties"]["allow_free_input"]["default"], true);
    assert_eq!(question["properties"]["default"]["default"], Value::Null);
    assert_eq!(
        question["properties"]["default"]["type"],
        serde_json::json!(["string", "null"])
    );
    assert!(!required.contains(&"allow_free_input"));
    assert!(!required.contains(&"default"));
    assert!(required.contains(&"prompt"));
    assert!(required.contains(&"options"));
    assert!(required.contains(&"allow_multi"));
}
