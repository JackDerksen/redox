//! Turning a cursor context into a completion, over HTTP.

use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::cancel::CancelToken;
use crate::chunks::ExtraChunk;
use crate::context::{CursorContext, LineMode};
use crate::error::AssistError;
use crate::fim::FimTemplate;
use crate::http::{self, Endpoint};

/// Which HTTP API the completion server speaks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Api {
    /// llama-server's `/infill`. The server builds the FIM prompt from the
    /// model's own tokens, including other files as repo-level context.
    #[default]
    Infill,
    /// llama-server's `/completion`, with a prompt Redox formats.
    Completion,
    /// An OpenAI-compatible `/v1/completions`, with a prompt Redox formats.
    OpenAi,
}

/// One request for text at the cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionRequest {
    /// The current file's path, as the model should see it.
    pub path: String,
    pub context: CursorContext,
    /// Code from other places, oldest first. Keep its order stable between
    /// requests so the server can reuse its prompt cache.
    pub extras: Vec<ExtraChunk>,
    /// Tokens to generate. 0 only processes the prompt, warming the server's
    /// cache for the next real request.
    pub n_predict: u32,
    /// Generation time limit, counted once the first line is done.
    pub max_predict_ms: u64,
}

/// Where the time went, as the server reports it.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Timings {
    /// Prompt tokens reused from the server's cache.
    pub cached_tokens: u64,
    /// Prompt tokens the server had to process.
    pub prompt_tokens: u64,
    pub prompt_ms: f64,
    pub predicted_tokens: u64,
    pub predicted_ms: f64,
}

impl Timings {
    pub fn total_ms(&self) -> f64 {
        self.prompt_ms + self.predicted_ms
    }
}

/// The model's raw answer, before clean-up.
#[derive(Debug, Clone, PartialEq)]
pub struct Completion {
    pub text: String,
    /// The server stopped at a limit and not at the model's own end, so the
    /// last line may be unfinished.
    pub cut_short: bool,
    pub timings: Option<Timings>,
}

/// Something that can complete code at a cursor.
pub trait CompletionBackend: Send {
    /// Blocks until the completion arrives, fails, or `cancel` fires.
    fn complete(
        &mut self,
        request: &CompletionRequest,
        cancel: &CancelToken,
    ) -> Result<Completion, AssistError>;
}

/// Talks to llama-server, or any server with an OpenAI-style completions API.
#[derive(Debug, Clone)]
pub struct HttpBackend {
    endpoint: Endpoint,
    api: Api,
    template: FimTemplate,
    model: String,
    timeout: Duration,
}

impl HttpBackend {
    /// `model` is only sent with [`Api::OpenAi`], whose servers may host
    /// several models.
    pub fn new(
        endpoint: Endpoint,
        api: Api,
        template: FimTemplate,
        model: impl Into<String>,
        timeout: Duration,
    ) -> Self {
        Self {
            endpoint,
            api,
            template,
            model: model.into(),
            timeout,
        }
    }

    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    fn route_and_body(&self, request: &CompletionRequest) -> (&'static str, Value) {
        match self.api {
            Api::Infill => ("/infill", infill_body(request)),
            Api::Completion => ("/completion", completion_body(self.template, request)),
            Api::OpenAi => (
                "/v1/completions",
                openai_body(self.template, &self.model, request),
            ),
        }
    }
}

impl CompletionBackend for HttpBackend {
    fn complete(
        &mut self,
        request: &CompletionRequest,
        cancel: &CancelToken,
    ) -> Result<Completion, AssistError> {
        let (route, body) = self.route_and_body(request);
        let response = http::post_json(&self.endpoint, route, &body, self.timeout, Some(cancel))?;
        if !(200..300).contains(&response.status) {
            return Err(AssistError::Http {
                status: response.status,
                message: error_message(&response.body),
            });
        }
        match self.api {
            Api::Infill | Api::Completion => {
                let completion = parse_llama_response(&response.body)?;
                Ok(unheal(completion, partial_word(&request.context.prompt)))
            }
            Api::OpenAi => parse_openai_response(&response.body),
        }
    }
}

/// The word the cursor is partway through, if any.
///
/// Small models guess badly from a prompt that stops mid-word: after
/// `counts.en` the 1.5B model suggests `ter(`, as if the next token can only
/// extend `en`. So llama-server requests leave the word out of the prompt,
/// letting the model start on a token boundary, and a grammar makes the answer
/// begin with the word anyway. [`unheal`] then removes it again. Only
/// llama-server understands the grammar, so OpenAI-style requests send the
/// whole line.
fn partial_word(prompt: &str) -> &str {
    let start = prompt
        .char_indices()
        .rev()
        .take_while(|(_, c)| c.is_alphanumeric() || *c == '_')
        .last()
        .map_or(prompt.len(), |(index, _)| index);
    &prompt[start..]
}

/// The cursor line before the cursor, without the partial word.
fn healed_prompt(context: &CursorContext) -> &str {
    let word = partial_word(&context.prompt);
    &context.prompt[..context.prompt.len() - word.len()]
}

/// A GBNF grammar for answers that start with `word`. A word is letters,
/// digits and underscores, so it needs no escaping.
fn starts_with_grammar(word: &str) -> String {
    format!("root ::= \"{word}\" ([^\\n] | \"\\n\")*")
}

/// Drops the partial word from the front of an answer to a healed prompt.
fn unheal(mut completion: Completion, word: &str) -> Completion {
    if !word.is_empty() {
        completion.text = completion
            .text
            .strip_prefix(word)
            .unwrap_or_default()
            .to_string();
    }
    completion
}

/// Adds the grammar for a healed prompt, if the cursor is partway through a
/// word.
fn heal(body: &mut Value, context: &CursorContext) {
    let word = partial_word(&context.prompt);
    if !word.is_empty() {
        body["grammar"] = json!(starts_with_grammar(word));
    }
}

/// Always takes the likeliest token, as the OpenAI-style request does with
/// temperature 0. Sampling from the top 40 as llama.vim does gave shorter
/// suggestions that were less often right or complete on real code, and a
/// different answer each time a spot was asked about. The `infill` sampler
/// stays, so the model's own end of text ends the answer.
fn llama_sampling(body: &mut Value) {
    body["samplers"] = json!(["top_k", "infill"]);
    body["top_k"] = json!(1);
    body["cache_prompt"] = json!(true);
    body["stream"] = json!(false);
}

fn n_indent(context: &CursorContext) -> usize {
    match context.mode {
        LineMode::Single => 0,
        LineMode::Multi { .. } => context.indent,
    }
}

fn stops(context: &CursorContext, template_stops: &[&str]) -> Vec<String> {
    let mut stops: Vec<String> = Vec::new();
    if context.mode == LineMode::Single {
        stops.push("\n".to_string());
    }
    stops.extend(template_stops.iter().map(|stop| stop.to_string()));
    stops
}

pub(crate) fn infill_body(request: &CompletionRequest) -> Value {
    let context = &request.context;
    let mut body = json!({
        "input_prefix": context.input_prefix,
        "input_suffix": context.input_suffix,
        "input_extra": request.extras,
        "prompt": healed_prompt(context),
        "n_predict": request.n_predict,
        "n_indent": n_indent(context),
        "stop": stops(context, &[]),
        "t_max_predict_ms": request.max_predict_ms,
    });
    llama_sampling(&mut body);
    heal(&mut body, context);
    body
}

pub(crate) fn completion_body(template: FimTemplate, request: &CompletionRequest) -> Value {
    let context = &request.context;
    let healed = CursorContext {
        prompt: healed_prompt(context).to_string(),
        ..context.clone()
    };
    let mut body = json!({
        "prompt": template.render(&request.path, &healed, &request.extras),
        "n_predict": request.n_predict,
        "n_indent": n_indent(context),
        "stop": stops(context, template.stop_sequences()),
        "t_max_predict_ms": request.max_predict_ms,
    });
    llama_sampling(&mut body);
    heal(&mut body, context);
    body
}

/// OpenAI's API allows at most four stop sequences.
const OPENAI_MAX_STOPS: usize = 4;

pub(crate) fn openai_body(
    template: FimTemplate,
    model: &str,
    request: &CompletionRequest,
) -> Value {
    let context = &request.context;
    let mut stops = stops(context, template.stop_sequences());
    stops.truncate(OPENAI_MAX_STOPS);
    json!({
        "model": model,
        "prompt": template.render(&request.path, context, &request.extras),
        // OpenAI-style servers reject 0, so a warm-up asks for one token.
        "max_tokens": request.n_predict.max(1),
        "stop": stops,
        "temperature": 0.0,
        "stream": false,
    })
}

pub(crate) fn parse_llama_response(body: &[u8]) -> Result<Completion, AssistError> {
    let value: Value =
        serde_json::from_slice(body).map_err(|error| AssistError::Decode(error.to_string()))?;
    let text = value
        .get("content")
        .and_then(Value::as_str)
        .ok_or_else(|| AssistError::Decode("no `content` in the response".to_string()))?;
    Ok(Completion {
        text: text.to_string(),
        cut_short: value.get("stop_type").and_then(Value::as_str) == Some("limit"),
        timings: value.get("timings").and_then(parse_timings),
    })
}

pub(crate) fn parse_openai_response(body: &[u8]) -> Result<Completion, AssistError> {
    let value: Value =
        serde_json::from_slice(body).map_err(|error| AssistError::Decode(error.to_string()))?;
    let text = value
        .pointer("/choices/0/text")
        .and_then(Value::as_str)
        .ok_or_else(|| AssistError::Decode("no `choices[0].text` in the response".to_string()))?;
    Ok(Completion {
        text: text.to_string(),
        cut_short: value
            .pointer("/choices/0/finish_reason")
            .and_then(Value::as_str)
            == Some("length"),
        timings: value.get("timings").and_then(parse_timings),
    })
}

fn parse_timings(value: &Value) -> Option<Timings> {
    let object = value.as_object()?;
    let count = |key: &str| object.get(key).and_then(Value::as_u64).unwrap_or(0);
    let millis = |key: &str| object.get(key).and_then(Value::as_f64).unwrap_or(0.0);
    Some(Timings {
        cached_tokens: count("cache_n"),
        prompt_tokens: count("prompt_n"),
        prompt_ms: millis("prompt_ms"),
        predicted_tokens: count("predicted_n"),
        predicted_ms: millis("predicted_ms"),
    })
}

/// The most useful line of an error response.
fn error_message(body: &[u8]) -> String {
    const LIMIT: usize = 200;
    if let Ok(value) = serde_json::from_slice::<Value>(body) {
        let message = value
            .pointer("/error/message")
            .or_else(|| value.get("error"))
            .or_else(|| value.get("message"))
            .and_then(Value::as_str);
        if let Some(message) = message {
            return message.to_string();
        }
    }
    let text = String::from_utf8_lossy(body);
    let text = text.trim();
    match text.char_indices().nth(LIMIT) {
        Some((index, _)) => format!("{}…", &text[..index]),
        None => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{http_response, serve};

    fn request(mode: LineMode) -> CompletionRequest {
        CompletionRequest {
            path: "src/main.rs".to_string(),
            context: CursorContext {
                input_prefix: "fn main() {\n".to_string(),
                prompt: "    let x = ".to_string(),
                line_suffix: String::new(),
                input_suffix: "\n}\n".to_string(),
                next_lines: vec!["}".to_string()],
                indent: 4,
                mode,
                loose_spaces: String::new(),
            },
            extras: vec![ExtraChunk {
                filename: "src/lib.rs".to_string(),
                text: "pub fn answer() {}".to_string(),
            }],
            n_predict: 64,
            max_predict_ms: 500,
        }
    }

    #[test]
    fn infill_body_sends_context_pieces_separately() {
        let body = infill_body(&request(LineMode::Single));
        assert_eq!(body["input_prefix"], "fn main() {\n");
        assert_eq!(body["prompt"], "    let x = ");
        assert_eq!(body["input_suffix"], "\n}\n");
        assert_eq!(body["input_extra"][0]["filename"], "src/lib.rs");
        assert_eq!(body["input_extra"][0]["text"], "pub fn answer() {}");
        assert_eq!(body["stop"], json!(["\n"]));
        assert_eq!(body["n_indent"], 0);
        assert_eq!(body["cache_prompt"], true);
        assert_eq!(body["samplers"], json!(["top_k", "infill"]));
        assert_eq!(body["top_k"], 1);
    }

    #[test]
    fn multi_line_requests_stop_at_indentation_not_newlines() {
        let body = infill_body(&request(LineMode::Multi { max_lines: 8 }));
        assert_eq!(body["stop"], json!([]));
        assert_eq!(body["n_indent"], 4);
        assert_eq!(body["t_max_predict_ms"], 500);
    }

    #[test]
    fn completion_body_renders_the_template() {
        let body = completion_body(FimTemplate::Qwen, &request(LineMode::Single));
        let prompt = body["prompt"].as_str().unwrap();
        assert!(prompt.starts_with("<|repo_name|>"), "{prompt}");
        assert!(prompt.ends_with("<|fim_middle|>    let x = "), "{prompt}");
        assert_eq!(body["stop"][0], "\n");
        assert!(body["stop"].as_array().unwrap().len() > 1);
    }

    #[test]
    fn openai_body_caps_stops_and_never_asks_for_zero_tokens() {
        let mut warm = request(LineMode::Single);
        warm.n_predict = 0;
        let body = openai_body(FimTemplate::Qwen, "qwen", &warm);
        assert_eq!(body["model"], "qwen");
        assert_eq!(body["max_tokens"], 1);
        assert_eq!(body["stop"].as_array().unwrap().len(), OPENAI_MAX_STOPS);
    }

    #[test]
    fn parses_llama_responses_with_timings() {
        let completion = parse_llama_response(
            br#"{"content":"42;","timings":{"cache_n":900,"prompt_n":12,"prompt_ms":8.5,"predicted_n":3,"predicted_ms":20.0}}"#,
        )
        .unwrap();
        assert_eq!(completion.text, "42;");
        assert!(!completion.cut_short);
        let timings = completion.timings.unwrap();
        assert_eq!(timings.cached_tokens, 900);
        assert_eq!(timings.prompt_tokens, 12);
        assert_eq!(timings.total_ms(), 28.5);
    }

    #[test]
    fn parses_openai_responses() {
        let completion = parse_openai_response(br#"{"choices":[{"text":"42;"}]}"#).unwrap();
        assert_eq!(completion.text, "42;");
        assert!(completion.timings.is_none());
        assert!(parse_openai_response(br#"{"choices":[]}"#).is_err());
    }

    #[test]
    fn notices_answers_the_server_cut_off() {
        let llama = |stop: &str| {
            let body = format!(r#"{{"content":"a\n  b","stop_type":"{stop}"}}"#);
            parse_llama_response(body.as_bytes()).unwrap().cut_short
        };
        assert!(llama("limit"));
        assert!(!llama("eos"));
        assert!(!llama("word"));

        let openai = |reason: &str| {
            let body = format!(r#"{{"choices":[{{"text":"a","finish_reason":"{reason}"}}]}}"#);
            parse_openai_response(body.as_bytes()).unwrap().cut_short
        };
        assert!(openai("length"));
        assert!(!openai("stop"));
    }

    #[test]
    fn error_messages_prefer_the_servers_explanation() {
        assert_eq!(
            error_message(br#"{"error":{"code":503,"message":"Loading model"}}"#),
            "Loading model"
        );
        assert_eq!(error_message(b"plain failure\n"), "plain failure");
    }

    #[test]
    fn http_backend_round_trip() {
        let server = serve(vec![
            http_response(200, r#"{"content":"42;"}"#),
            http_response(503, r#"{"error":{"message":"Loading model"}}"#),
        ]);
        let mut backend = HttpBackend::new(
            server.endpoint.clone(),
            Api::Infill,
            FimTemplate::Qwen,
            "unused",
            Duration::from_secs(5),
        );
        let token = CancelToken::new();
        let completion = backend
            .complete(&request(LineMode::Single), &token)
            .unwrap();
        assert_eq!(completion.text, "42;");

        let error = backend
            .complete(&request(LineMode::Single), &token)
            .unwrap_err();
        assert!(
            matches!(&error, AssistError::Http { status: 503, message } if message == "Loading model"),
            "{error:?}"
        );

        let requests = server.requests();
        assert!(requests[0].starts_with("POST /infill "));
    }

    fn mid_word(prompt: &str) -> CompletionRequest {
        let mut request = request(LineMode::Single);
        request.context.prompt = prompt.to_string();
        request
    }

    #[test]
    fn partial_words_are_letters_digits_and_underscores_before_the_cursor() {
        for (prompt, word) in [
            ("    let x = ", ""),
            ("        *counts.en", "en"),
            ("fo", "fo"),
            ("    my_var2", "my_var2"),
            ("let café", "café"),
            ("call(", ""),
            ("", ""),
        ] {
            assert_eq!(partial_word(prompt), word, "{prompt:?}");
        }
    }

    #[test]
    fn llama_requests_leave_the_partial_word_to_a_grammar() {
        let request = mid_word("        *counts.en");
        let body = infill_body(&request);
        assert_eq!(body["prompt"], "        *counts.");
        assert_eq!(body["grammar"], r#"root ::= "en" ([^\n] | "\n")*"#);

        let body = completion_body(FimTemplate::Qwen, &request);
        let prompt = body["prompt"].as_str().unwrap();
        assert!(
            prompt.ends_with("<|fim_middle|>        *counts."),
            "{prompt}"
        );
        assert_eq!(body["grammar"], infill_body(&request)["grammar"]);

        let at_a_boundary = infill_body(&mid_word("    let x = "));
        assert_eq!(at_a_boundary["prompt"], "    let x = ");
        assert!(at_a_boundary.get("grammar").is_none());
    }

    #[test]
    fn openai_requests_send_the_whole_line_without_a_grammar() {
        let body = openai_body(FimTemplate::Qwen, "qwen", &mid_word("    counts.en"));
        let prompt = body["prompt"].as_str().unwrap();
        assert!(prompt.ends_with("<|fim_middle|>    counts.en"), "{prompt}");
        assert!(body.get("grammar").is_none());
    }

    #[test]
    fn answers_lose_the_partial_word_or_are_dropped() {
        let answer = |text: &str| Completion {
            text: text.to_string(),
            cut_short: false,
            timings: None,
        };
        assert_eq!(unheal(answer("entry(word)"), "en").text, "try(word)");
        assert_eq!(unheal(answer("en"), "en").text, "");
        assert_eq!(unheal(answer("word"), "co").text, "", "ignored the grammar");
        assert_eq!(unheal(answer("42;"), "").text, "42;");
    }

    #[test]
    fn http_backend_strips_the_partial_word_from_llama_answers() {
        let server = serve(vec![http_response(200, r#"{"content":"entry(word)"}"#)]);
        let mut backend = HttpBackend::new(
            server.endpoint.clone(),
            Api::Infill,
            FimTemplate::Qwen,
            "unused",
            Duration::from_secs(5),
        );
        let completion = backend
            .complete(&mid_word("counts.en"), &CancelToken::new())
            .unwrap();
        assert_eq!(completion.text, "try(word)");
    }
}
