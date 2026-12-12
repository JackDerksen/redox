//! Fill-in-the-middle prompt formats, for servers that don't format prompts
//! themselves.
//!
//! llama-server's `/infill` endpoint reads the FIM tokens from the model and
//! builds the prompt on its own, so Qwen models never go through this module
//! when the API is [`Api::Infill`](crate::Api::Infill). Other models, and other
//! servers, need Redox to build the prompt text itself.

use serde::Deserialize;

use crate::chunks::ExtraChunk;
use crate::context::CursorContext;

/// A model family's fill-in-the-middle prompt format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FimTemplate {
    /// Qwen2.5-Coder and Qwen3-Coder: prefix, suffix, middle, with repo-level
    /// `<|repo_name|>` / `<|file_sep|>` tokens for other files.
    Qwen,
    /// JetBrains Mellum: suffix first, then prefix, with `<filename>` before
    /// each file.
    Mellum,
}

impl FimTemplate {
    /// Builds the full prompt for a completion at the cursor.
    ///
    /// The text the model generates continues `context.prompt`, the part of
    /// the cursor line before the cursor.
    pub fn render(self, path: &str, context: &CursorContext, extras: &[ExtraChunk]) -> String {
        let extras_len: usize = extras
            .iter()
            .map(|chunk| chunk.filename.len() + chunk.text.len() + 16)
            .sum();
        let mut out = String::with_capacity(
            extras_len
                + context.input_prefix.len()
                + context.prompt.len()
                + context.input_suffix.len()
                + 64,
        );
        match self {
            Self::Qwen => {
                if !extras.is_empty() {
                    out.push_str("<|repo_name|>project\n");
                    for chunk in extras {
                        out.push_str("<|file_sep|>");
                        push_file(&mut out, &chunk.filename, &chunk.text);
                    }
                    out.push_str("<|file_sep|>");
                    out.push_str(path);
                    out.push('\n');
                }
                out.push_str("<|fim_prefix|>");
                out.push_str(&context.input_prefix);
                out.push_str("<|fim_suffix|>");
                out.push_str(&context.input_suffix);
                out.push_str("<|fim_middle|>");
                out.push_str(&context.prompt);
            }
            Self::Mellum => {
                for chunk in extras {
                    out.push_str("<filename>");
                    push_file(&mut out, &chunk.filename, &chunk.text);
                }
                out.push_str("<filename>");
                out.push_str(path);
                out.push('\n');
                out.push_str("<fim_suffix>");
                out.push_str(&context.input_suffix);
                out.push_str("<fim_prefix>");
                out.push_str(&context.input_prefix);
                out.push_str(&context.prompt);
                out.push_str("<fim_middle>");
            }
        }
        out
    }

    /// Strings that end generation if the model emits them as text.
    pub fn stop_sequences(self) -> &'static [&'static str] {
        match self {
            Self::Qwen => &[
                "<|endoftext|>",
                "<|file_sep|>",
                "<|fim_prefix|>",
                "<|fim_suffix|>",
                "<|fim_middle|>",
                "<|fim_pad|>",
                "<|repo_name|>",
            ],
            Self::Mellum => &[
                "<|endoftext|>",
                "<filename>",
                "<fim_prefix>",
                "<fim_suffix>",
                "<fim_middle>",
            ],
        }
    }
}

fn push_file(out: &mut String, filename: &str, text: &str) {
    out.push_str(filename);
    out.push('\n');
    out.push_str(text);
    if !text.ends_with('\n') {
        out.push('\n');
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::LineMode;

    fn context() -> CursorContext {
        CursorContext {
            input_prefix: "fn main() {\n".to_string(),
            prompt: "    let x = ".to_string(),
            line_suffix: String::new(),
            input_suffix: "\n}\n".to_string(),
            next_lines: vec!["}".to_string()],
            indent: 4,
            mode: LineMode::Single,
            loose_spaces: String::new(),
        }
    }

    fn extra() -> ExtraChunk {
        ExtraChunk {
            filename: "src/lib.rs".to_string(),
            text: "pub fn answer() -> u32 { 42 }".to_string(),
        }
    }

    #[test]
    fn qwen_without_extras_is_plain_fim() {
        let prompt = FimTemplate::Qwen.render("src/main.rs", &context(), &[]);
        assert_eq!(
            prompt,
            "<|fim_prefix|>fn main() {\n<|fim_suffix|>\n}\n<|fim_middle|>    let x = "
        );
    }

    #[test]
    fn qwen_puts_other_files_in_a_repo_block_before_the_current_file() {
        let prompt = FimTemplate::Qwen.render("src/main.rs", &context(), &[extra()]);
        assert_eq!(
            prompt,
            "<|repo_name|>project\n\
             <|file_sep|>src/lib.rs\npub fn answer() -> u32 { 42 }\n\
             <|file_sep|>src/main.rs\n\
             <|fim_prefix|>fn main() {\n<|fim_suffix|>\n}\n<|fim_middle|>    let x = "
        );
    }

    #[test]
    fn mellum_is_suffix_first_and_ends_at_the_middle_token() {
        let prompt = FimTemplate::Mellum.render("src/main.rs", &context(), &[extra()]);
        assert_eq!(
            prompt,
            "<filename>src/lib.rs\npub fn answer() -> u32 { 42 }\n\
             <filename>src/main.rs\n\
             <fim_suffix>\n}\n<fim_prefix>fn main() {\n    let x = <fim_middle>"
        );
    }
}
