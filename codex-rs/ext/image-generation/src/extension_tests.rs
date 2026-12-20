//! WitLex fork (D296): an OpenAI-compatible Images API's tool follows the step's image model.

use super::compatible_images_api;
use crate::tool::CompatibleImagesApi;
use codex_config::types::StepImageGenerationModel;
use pretty_assertions::assert_eq;

#[test]
fn a_compatible_images_api_takes_the_step_s_image_model() {
    let step_model = StepImageGenerationModel("qwen-image-3.0".to_string());
    assert_eq!(
        compatible_images_api(
            /*openai_compatible_images*/ true,
            /*edits_via_generations*/ true,
            Some(&step_model),
        ),
        Some(CompatibleImagesApi {
            model: "qwen-image-3.0".to_string(),
            edits_via_generations: true,
        })
    );
    // A step whose model names no image model, or a provider without such an API, has none.
    assert_eq!(
        compatible_images_api(
            /*openai_compatible_images*/ true, /*edits_via_generations*/ true, None
        ),
        None
    );
    assert_eq!(
        compatible_images_api(
            /*openai_compatible_images*/ false,
            /*edits_via_generations*/ false,
            Some(&step_model),
        ),
        None
    );
}
