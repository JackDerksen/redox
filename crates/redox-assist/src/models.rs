//! The built-in model choices.
//!
//! Each entry names a GGUF on Hugging Face that `llama-server -hf` downloads on
//! first use and caches. All are Qwen models, whose FIM tokens llama-server's
//! `/infill` endpoint understands. The 1.5B and 7B entries are the GGUFs
//! llama-server's own `--fim-qwen-*-default` presets use.

use std::path::{Path, PathBuf};

use crate::fim::FimTemplate;

/// How demanding a model is to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelTier {
    /// Small and fast. Suggestions keep up with typing.
    Default,
    /// Better suggestions, slower to arrive, on a laptop with 16 GB.
    Balanced,
    /// The best suggestions here, for a machine with 32 GB or more.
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

    /// Whether llama-server has already downloaded this model, so starting it
    /// needs no download. Looks where llama-server keeps `-hf` downloads: the
    /// Hugging Face cache, and llama.cpp's own cache from older versions.
    pub fn is_downloaded(&self) -> bool {
        self.is_downloaded_in(&hub_caches(), &llama_caches())
    }

    fn is_downloaded_in(&self, hub_caches: &[PathBuf], llama_caches: &[PathBuf]) -> bool {
        let quant = self.quant.to_ascii_lowercase();
        let is_weights = |name: &str| {
            let name = name.to_ascii_lowercase();
            name.ends_with(".gguf") && name.contains(&quant)
        };
        let repo_dir = format!("models--{}", self.hf_repo.replace('/', "--"));
        let in_hub = hub_caches.iter().any(|cache| {
            subdirectories(&cache.join(&repo_dir).join("snapshots"))
                .iter()
                .any(|snapshot| file_names(snapshot).iter().any(|name| is_weights(name)))
        });
        // Older llama.cpp names a download `org_repo_file.gguf`.
        let flat_prefix = format!("{}_", self.hf_repo.replace('/', "_"));
        in_hub
            || llama_caches.iter().any(|cache| {
                file_names(cache)
                    .iter()
                    .any(|name| name.starts_with(&flat_prefix) && is_weights(name))
            })
    }
}

fn hub_caches() -> Vec<PathBuf> {
    let var = |name| std::env::var_os(name).filter(|value| !value.is_empty());
    let mut caches = Vec::new();
    if let Some(cache) = var("HF_HUB_CACHE") {
        caches.push(PathBuf::from(cache));
    }
    if let Some(home) = var("HF_HOME") {
        caches.push(PathBuf::from(home).join("hub"));
    }
    if let Some(home) = var("HOME") {
        caches.push(PathBuf::from(home).join(".cache/huggingface/hub"));
    }
    caches
}

fn llama_caches() -> Vec<PathBuf> {
    let var = |name| std::env::var_os(name).filter(|value| !value.is_empty());
    let mut caches = Vec::new();
    if let Some(cache) = var("LLAMA_CACHE") {
        caches.push(PathBuf::from(cache));
    }
    if let Some(home) = var("HOME") {
        let home = PathBuf::from(home);
        caches.push(home.join("Library/Caches/llama.cpp"));
        caches.push(home.join(".cache/llama.cpp"));
    }
    caches
}

fn subdirectories(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect()
}

fn file_names(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect()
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
        id: "qwen2.5-coder-7b",
        name: "Qwen2.5-Coder 7B",
        tier: ModelTier::Balanced,
        hf_repo: "ggml-org/Qwen2.5-Coder-7B-Q8_0-GGUF",
        quant: "Q8_0",
        size_gb: 8.1,
        license: "Apache-2.0",
        template: FimTemplate::Qwen,
        ctx_size: 16_384,
        summary: "Better suggestions for about 9 GB of memory, but each takes several times as long as the default's.",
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
    fn there_is_one_model_per_tier_from_light_to_heavy() {
        let tiers: Vec<_> = MODELS.iter().map(|spec| spec.tier).collect();
        assert_eq!(
            tiers,
            [ModelTier::Default, ModelTier::Balanced, ModelTier::Heavy]
        );
        assert_eq!(MODELS[2].id, "qwen3-coder-30b-a3b");
    }

    #[test]
    fn finds_downloads_in_either_cache_layout() {
        let root = std::env::temp_dir().join(format!(
            "redox-assist-models-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let hub = root.join("hub");
        let legacy = root.join("llama.cpp");
        let spec = model(DEFAULT_MODEL).unwrap();
        let heavy = model("qwen3-coder-30b-a3b").unwrap();
        assert!(!spec.is_downloaded_in(std::slice::from_ref(&hub), std::slice::from_ref(&legacy)));

        let snapshot = hub
            .join("models--ggml-org--Qwen2.5-Coder-1.5B-Q8_0-GGUF")
            .join("snapshots")
            .join("abc123");
        std::fs::create_dir_all(&snapshot).unwrap();
        std::fs::write(snapshot.join("qwen2.5-coder-1.5b-q8_0.gguf"), "").unwrap();
        assert!(spec.is_downloaded_in(std::slice::from_ref(&hub), &[]));

        // Another quant of the same repo is not this model.
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(
            legacy.join(
                "unsloth_Qwen3-Coder-30B-A3B-Instruct-GGUF_Qwen3-Coder-30B-A3B-Instruct-Q8_0.gguf",
            ),
            "",
        )
        .unwrap();
        assert!(!heavy.is_downloaded_in(&[], std::slice::from_ref(&legacy)));
        std::fs::write(
            legacy.join("unsloth_Qwen3-Coder-30B-A3B-Instruct-GGUF_Qwen3-Coder-30B-A3B-Instruct-Q4_K_M.gguf"),
            "",
        )
        .unwrap();
        assert!(heavy.is_downloaded_in(&[], &[legacy]));
        std::fs::remove_dir_all(root).unwrap();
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
