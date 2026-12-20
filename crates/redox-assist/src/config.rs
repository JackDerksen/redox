use std::path::PathBuf;

use serde::Deserialize;

use crate::backend::Api;
use crate::error::AssistError;
use crate::fim::FimTemplate;
use crate::http::Endpoint;
use crate::models::{self, DEFAULT_MODEL};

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
    /// Offer inline suggestions as you type. When off, wait for an
    /// explicit request. Normal-mode fixes have their own switch.
    pub automatic: bool,
    /// How long typing must pause before asking for a suggestion.
    pub debounce_ms: u64,
    /// Suggest several lines at once where nothing follows the cursor on its
    /// line. Off keeps every suggestion on the cursor line.
    pub multiline: bool,
    /// How many lines a multi-line suggestion runs to before it stops at
    /// the next line that leaves no bracket open. A block the cursor line
    /// opens is suggested to its end. Finishing a block may take up to
    /// [`BLOCK_ALLOWANCE`](crate::context::BLOCK_ALLOWANCE) times as many
    /// lines, tokens and time.
    pub max_lines: usize,
    /// Offer fixes in normal mode: for spacing, typos and long lines in the
    /// line just edited, on leaving insert mode, and for a diagnostic jumped
    /// to from the diagnostics list. `:assist fix` asks either way.
    pub fixes: bool,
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
            automatic: true,
            debounce_ms: 100,
            multiline: true,
            fixes: true,
            max_lines: 8,
            n_predict: 128,
            max_predict_ms: 1000,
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

impl AssistConfig {
    /// The most lines a suggestion may span under these settings.
    pub fn line_limit(&self) -> usize {
        if self.multiline {
            self.max_lines.max(1)
        } else {
            1
        }
    }

    /// Checks what can be checked without starting anything.
    ///
    /// `model` must be a built-in model id, or a Hugging Face `repo:quant`
    /// (anything with a `/`), unless `model_path` is set or the server isn't
    /// managed. An unmanaged server needs a valid `endpoint`.
    pub fn validate(&self) -> Result<(), AssistError> {
        if models::model(&self.model).is_none()
            && self.managed
            && self.model_path.is_none()
            && !self.model.contains('/')
        {
            return Err(AssistError::UnknownModel(
                self.model.clone(),
                models::model_ids(),
            ));
        }
        if !self.managed {
            Endpoint::parse(&self.endpoint)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multiline_off_limits_suggestions_to_one_line() {
        let config = AssistConfig::default();
        assert_eq!(config.line_limit(), 8);
        let single = AssistConfig {
            multiline: false,
            ..config.clone()
        };
        assert_eq!(single.line_limit(), 1);
        let zero = AssistConfig {
            max_lines: 0,
            ..config
        };
        assert_eq!(zero.line_limit(), 1);
    }

    #[test]
    fn validate_accepts_built_in_and_hugging_face_models() {
        assert!(AssistConfig::default().validate().is_ok());
        for model in ["qwen3-coder-30b-a3b", "someone/Some-Model-GGUF:Q4_K_M"] {
            let config = AssistConfig {
                model: model.to_string(),
                ..AssistConfig::default()
            };
            assert!(config.validate().is_ok(), "{model}");
        }
    }

    #[test]
    fn validate_rejects_unknown_models_and_bad_endpoints() {
        let unknown = AssistConfig {
            model: "qwen-typo".to_string(),
            ..AssistConfig::default()
        };
        assert!(matches!(
            unknown.validate(),
            Err(AssistError::UnknownModel(..))
        ));
        let local_file = AssistConfig {
            model_path: Some(PathBuf::from("/models/custom.gguf")),
            ..unknown.clone()
        };
        assert!(local_file.validate().is_ok());
        let bad_endpoint = AssistConfig {
            managed: false,
            endpoint: "https://example.com".to_string(),
            ..AssistConfig::default()
        };
        assert!(bad_endpoint.validate().is_err());
    }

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
