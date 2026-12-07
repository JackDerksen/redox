//! The built-in model choices.
//!
//! Each entry names a GGUF on Hugging Face that `llama-server -hf` downloads on
//! first use and caches. Both are Qwen models, whose FIM tokens llama-server's
//! `/infill` endpoint understands.

use crate::fim::FimTemplate;

/// How demanding a model is to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelTier {
    /// Small and fast. Suggestions keep up with typing.
    Default,
    /// Better suggestions for more memory and latency.
    Heavy,
}

/// A model Redox knows how to download and run.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModelSpec {
    /// Stable identifier used in config (`assist.model`).
    pub id: &'static str,
    pub name: &'static str,
    pub tier: ModelTier,
    /// Hugging Face repository holding the GGUF.
    pub hf_repo: &'static str,
    /// Quantization, matched case-insensitively against the repo's file names.
    pub quant: &'static str,
    /// Approximate download and resident size of the weights.
    pub size_gb: f32,
    pub license: &'static str,
    pub template: FimTemplate,
    /// Context window passed to llama-server as `-c`.
    ///
    /// Never leave this to the model: `-c 0` loads the model's native window,
    /// which for Qwen3-Coder is 256k tokens, and its KV cache alone would be
    /// bigger than the weights.
    pub ctx_size: u32,
    pub summary: &'static str,
}

impl ModelSpec {
    /// The `-hf` argument for llama-server: `repo:quant`.
    pub fn hf_arg(&self) -> String {
        format!("{}:{}", self.hf_repo, self.quant)
    }
}

/// The model used when config doesn't name one.
pub const DEFAULT_MODEL: &str = "qwen2.5-coder-1.5b";

/// Every built-in model, default first.
pub const MODELS: &[ModelSpec] = &[
    ModelSpec {
        id: "qwen2.5-coder-1.5b",
        name: "Qwen2.5-Coder 1.5B",
        tier: ModelTier::Default,
        hf_repo: "ggml-org/Qwen2.5-Coder-1.5B-Q8_0-GGUF",
        quant: "Q8_0",
        size_gb: 1.6,
        license: "Apache-2.0",
        template: FimTemplate::Qwen,
        ctx_size: 16_384,
        summary: "Small and fast; the default.",
    },
    ModelSpec {
        id: "qwen3-coder-30b-a3b",
        name: "Qwen3-Coder 30B-A3B",
        tier: ModelTier::Heavy,
        hf_repo: "unsloth/Qwen3-Coder-30B-A3B-Instruct-GGUF",
        quant: "Q4_K_M",
        size_gb: 18.6,
        license: "Apache-2.0",
        template: FimTemplate::Qwen,
        ctx_size: 16_384,
        summary: "Smarter but heavier: about 20 GB of memory and a slower first suggestion in each file.",
    },
];

/// Looks up a built-in model by id, ignoring case.
pub fn model(id: &str) -> Option<&'static ModelSpec> {
    MODELS.iter().find(|spec| spec.id.eq_ignore_ascii_case(id))
}

/// The ids of every built-in model, for error messages.
pub fn model_ids() -> String {
    MODELS
        .iter()
        .map(|spec| spec.id)
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_model_exists_and_is_the_default_tier() {
        let spec = model(DEFAULT_MODEL).expect("default model is in the list");
        assert_eq!(spec.tier, ModelTier::Default);
        assert_eq!(MODELS[0].id, DEFAULT_MODEL);
    }

    #[test]
    fn there_is_one_heavy_model() {
        let heavy: Vec<_> = MODELS
            .iter()
            .filter(|spec| spec.tier == ModelTier::Heavy)
            .collect();
        assert_eq!(heavy.len(), 1);
        assert_eq!(heavy[0].id, "qwen3-coder-30b-a3b");
    }

    #[test]
    fn hf_arg_joins_repo_and_quant() {
        assert_eq!(
            model("QWEN2.5-CODER-1.5B").unwrap().hf_arg(),
            "ggml-org/Qwen2.5-Coder-1.5B-Q8_0-GGUF:Q8_0"
        );
    }

    #[test]
    fn every_model_has_a_fixed_context_window() {
        assert!(MODELS.iter().all(|spec| spec.ctx_size > 0));
    }
}
