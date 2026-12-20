use super::super::ReasoningEffortPreset;
use super::super::tests::test_model;
use super::ReasoningEffort;
use pretty_assertions::assert_eq;

#[test]
fn resolves_ultra_using_model_override_and_supported_fallbacks() {
    use ReasoningEffort::High;
    use ReasoningEffort::Low;
    use ReasoningEffort::Max;
    use ReasoningEffort::Medium;
    use ReasoningEffort::Ultra;
    use ReasoningEffort::XHigh;

    for (supported, multi_agent_effort, expected) in [
        (vec![High, Max, Ultra], Some(High), High),
        (vec![High, Max, Ultra], None, Max),
        (vec![High, XHigh, Ultra], None, XHigh),
        (vec![High, XHigh, Ultra], Some(Ultra), XHigh),
        (vec![High, XHigh, Ultra], Some(Low), XHigh),
        (vec![], None, Medium),
    ] {
        let mut model = test_model(/*spec*/ None);
        model.supported_reasoning_levels = supported
            .into_iter()
            .map(|effort| ReasoningEffortPreset {
                effort,
                description: String::new(),
            })
            .collect();
        model.multi_agent_reasoning_effort = multi_agent_effort;
        assert_eq!(model.resolve_reasoning_effort(Ultra), expected);
    }
}

#[test]
fn preserves_native_efforts_and_translates_persistent_mode() {
    let model = test_model(/*spec*/ None);
    for effort in [
        ReasoningEffort::Low,
        ReasoningEffort::Medium,
        ReasoningEffort::High,
        ReasoningEffort::Max,
        ReasoningEffort::Custom("future-effort".to_string()),
    ] {
        assert_eq!(model.resolve_reasoning_effort(effort.clone()), effort);
    }
    assert_eq!(
        model.resolve_reasoning_effort(ReasoningEffort::Persistent),
        ReasoningEffort::Custom("disabled".to_string()),
    );
}

// WitLex fork (D293): a provider without a `disabled` effort names the one Persistent sends.
#[test]
fn persistent_mode_sends_the_catalogue_effort_when_named() {
    let mut model = test_model(/*spec*/ None);
    model.supported_reasoning_levels = [
        ReasoningEffort::Low,
        ReasoningEffort::XHigh,
        ReasoningEffort::Ultra,
        ReasoningEffort::Persistent,
    ]
    .into_iter()
    .map(|effort| ReasoningEffortPreset {
        effort,
        description: String::new(),
    })
    .collect();
    model.persistent_reasoning_effort = Some(ReasoningEffort::XHigh);
    assert_eq!(
        model.resolve_reasoning_effort(ReasoningEffort::Persistent),
        ReasoningEffort::XHigh,
    );
    // A catalogue that names Persistent itself (or nothing) keeps Codex's wire value.
    model.persistent_reasoning_effort = Some(ReasoningEffort::Persistent);
    assert_eq!(
        model.resolve_reasoning_effort(ReasoningEffort::Persistent),
        ReasoningEffort::Custom("disabled".to_string()),
    );
    // WitLex fork (D296): so does one the model does not support, or Ultra.
    for effort in [ReasoningEffort::High, ReasoningEffort::Ultra] {
        model.persistent_reasoning_effort = Some(effort);
        assert_eq!(
            model.resolve_reasoning_effort(ReasoningEffort::Persistent),
            ReasoningEffort::Custom("disabled".to_string()),
        );
    }
}

#[test]
fn model_info_reads_the_persistent_effort_and_image_model() {
    let mut value = serde_json::to_value(test_model(/*spec*/ None)).expect("model json");
    value["persistent_reasoning_effort"] = serde_json::json!("xhigh");
    value["image_generation_model"] = serde_json::json!("qwen-image-3.0");
    let model: super::ModelInfo = serde_json::from_value(value).expect("model");
    assert_eq!(
        model.persistent_reasoning_effort,
        Some(ReasoningEffort::XHigh)
    );
    assert_eq!(
        model.image_generation_model.as_deref(),
        Some("qwen-image-3.0")
    );
}
