use std::path::PathBuf;

use serde::Deserialize;

use crate::backend::Api;
use crate::fim::FimTemplate;
use crate::models::DEFAULT_MODEL;

/// The `[assist]` config section.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AssistConfig {
    /// Off unless turned on: suggestions need a model download and memory.
    pub enabled: bool,
    /// A built-in model id (see [`crate::MODELS`]). With `api = "openai"`, the
    /// model name sent to the server instead.
    pub model: String,
    /// A local `.gguf` to run instead of downloading `model`'s weights.
    pub model_path: Option<PathBuf>,
    /// The prompt format for `model_path` or a non-`infill` API. Defaults to
    /// the built-in model's format.
    pub template: Option<FimTemplate>,
    /// Start and stop `llama-server` with Redox. When false, connect to
    /// `endpoint` instead.
    pub managed: bool,
    pub server_path: PathBuf,
    /// Extra arguments for a managed `llama-server`.
    pub server_args: Vec<String>,
    /// Context window for a managed server. Defaults to the model's.
    pub ctx_size: Option<u32>,
    /// The server to use when `managed` is false.
    pub endpoint: String,
    pub api: Api,
    /// How long typing must pause before asking for a suggestion.
    pub debounce_ms: u64,
    /// The most lines one suggestion may span. 1 keeps suggestions on the
    /// cursor line.
    pub max_lines: usize,
    /// The most tokens one suggestion may generate.
    pub n_predict: u32,
    /// Generation time limit once the suggestion has passed its first line.
    pub max_predict_ms: u64,
    /// Give up on a request after this long.
    pub request_timeout_ms: u64,
    /// Lines before the cursor sent as context.
    pub prefix_lines: usize,
    /// Lines after the cursor sent as context.
    pub suffix_lines: usize,
    /// Send chunks of other recently visited code as extra context.
    pub extra_context: bool,
    /// How many chunks of other code to keep.
    pub ring_chunks: usize,
    /// Lines per chunk of other code.
    pub chunk_lines: usize,
    /// Stop a managed server after this many idle seconds. 0 keeps it running
    /// while Redox is open, so suggestions never wait for a model load.
    pub idle_shutdown_secs: u64,
    /// Files never read for context or suggestions. Patterns without a `/`
    /// match the file name; others match the path. `*`, `?` and `**` work.
    pub exclude: Vec<String>,
}

impl Default for AssistConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            model: DEFAULT_MODEL.to_string(),
            model_path: None,
            template: None,
            managed: true,
            server_path: PathBuf::from("llama-server"),
            server_args: Vec::new(),
            ctx_size: None,
            endpoint: "http://127.0.0.1:8012".to_string(),
            api: Api::Infill,
            debounce_ms: 100,
            max_lines: 1,
            n_predict: 64,
            max_predict_ms: 500,
            request_timeout_ms: 30_000,
            prefix_lines: 256,
            suffix_lines: 64,
            extra_context: true,
            ring_chunks: 8,
            chunk_lines: 64,
            idle_shutdown_secs: 0,
            exclude: [
                ".env",
                ".env.*",
                "*.pem",
                "*.key",
                "*.p12",
                "*.pfx",
                "id_rsa*",
                "id_ed25519*",
                ".netrc",
                ".npmrc",
                "**/secrets/**",
            ]
            .into_iter()
            .map(String::from)
            .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_section_uses_defaults() {
        let config: AssistConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(config, AssistConfig::default());
        assert!(!config.enabled);
        assert_eq!(config.model, DEFAULT_MODEL);
    }

    #[test]
    fn enums_use_lowercase_names() {
        let config: AssistConfig =
            serde_json::from_str(r#"{"api": "openai", "template": "mellum"}"#).unwrap();
        assert_eq!(config.api, Api::OpenAi);
        assert_eq!(config.template, Some(FimTemplate::Mellum));
    }

    #[test]
    fn unknown_keys_are_rejected() {
        assert!(serde_json::from_str::<AssistConfig>(r#"{"modle": "x"}"#).is_err());
    }
}
