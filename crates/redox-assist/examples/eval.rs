//! Measures suggestions on real code, through the engine's own context
//! building and clean-up.
//!
//! It hides code from a project, asks a running llama-server for it the way
//! Redox would, and compares the answer with what was there:
//!
//! ```text
//! llama-server -hf ggml-org/Qwen2.5-Coder-1.5B-Q8_0-GGUF:Q8_0 --port 8099 \
//!     -c 16384 -np 1 -b 1024 -ub 1024 --cache-reuse 256
//! cargo run -p redox-assist --release --example eval -- --repo . --task line
//! ```
//!
//! `--task line` hides the rest of a line: from the start of its code, after a
//! space or punctuation, or partway through a word. `--task block` hides the
//! body of a block, as when writing a new function, and asks for several
//! lines. `--context` lists what to send besides the current file, and each
//! is measured on the same spots: `file` sends nothing else.
//!
//! `--task fix` asks for single lines anew, as a fix does: lines as they are,
//! where any fix is a false alarm, and lines with a typo or a spacing slip
//! planted in them, where the fix should restore the original. `--no-model`
//! leaves the model out, to measure the fixes made without it.
//!
//! Spots come from different files, so each prompt starts cold. With
//! `--keystroke`, each spot is first asked for with one character fewer, as if
//! it had just been typed, and the timings are the second request's: the cost
//! of a keystroke once the server has the file cached.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use redox_assist::{
    Api, AssistConfig, CancelToken, Completion, CompletionBackend, CompletionRequest,
    ContextLimits, Endpoint, FimTemplate, FixTarget, HttpBackend, cursor_context,
    finish_completion, plan_fix,
};
use redox_core::{Pos, TextBuffer};

fn main() {
    let args = match Args::parse(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(message) => {
            eprintln!("{message}\n\n{USAGE}");
            std::process::exit(2);
        }
    };
    let files = source_files(&args.repo, &args.extensions);
    let mut rng = Rng(args.seed.max(1));
    if args.task == Task::Fix {
        run_fixes(&args, &files, &mut rng);
        return;
    }
    let spots = match args.task {
        Task::Line | Task::Fix => line_spots(&files, args.samples, &mut rng),
        Task::Block => block_spots(&files, args.samples, &mut rng),
    };
    println!(
        "{} {} spots from {} files under {}",
        spots.len(),
        args.task.name(),
        files.len(),
        args.repo.display()
    );
    let endpoint = Endpoint::parse(&args.endpoint).unwrap_or_else(|error| {
        eprintln!("{error}");
        std::process::exit(2);
    });
    let mut backend = HttpBackend::new(
        endpoint,
        Api::Infill,
        FimTemplate::Qwen,
        "",
        Duration::from_secs(60),
    );
    let defaults = AssistConfig::default();
    let limits = ContextLimits {
        prefix_lines: args.prefix_lines.unwrap_or(defaults.prefix_lines),
        suffix_lines: args.suffix_lines.unwrap_or(defaults.suffix_lines),
        max_lines: match args.task {
            Task::Line | Task::Fix => 1,
            Task::Block => defaults.max_lines,
        },
        ..ContextLimits::default()
    };
    for context_kind in &args.contexts {
        let mut results = Vec::new();
        for spot in &spots {
            let Some(context) = cursor_context(&spot.visible, spot.cursor, &limits) else {
                continue;
            };
            let extras = match context_kind {
                ContextKind::File => Vec::new(),
            };
            let request = CompletionRequest {
                path: spot.path.to_string_lossy().into_owned(),
                context: context.clone(),
                extras,
                n_predict: defaults.n_predict,
                max_predict_ms: defaults.max_predict_ms,
                // Measures whole answers, as before streaming.
                stream: false,
            };
            if args.keystroke
                && let Some(earlier) = spot.one_character_earlier()
                && let Some(earlier) = cursor_context(&earlier.0, earlier.1, &limits)
            {
                let warm = CompletionRequest {
                    context: earlier,
                    ..request.clone()
                };
                let _ = backend.complete(&warm, &CancelToken::new());
            }
            let started = Instant::now();
            let completion = match backend.complete(&request, &CancelToken::new()) {
                Ok(completion) => completion,
                Err(error) => {
                    eprintln!("request failed: {error}");
                    std::process::exit(1);
                }
            };
            let elapsed = started.elapsed();
            let text = finish_completion(&completion, &context).unwrap_or_default();
            let result = score(args.task, spot, &text, &completion, elapsed);
            if args.verbose {
                print_spot(spot, &text, &result);
            }
            results.push(result);
        }
        report(args.task, context_kind.name(), &results);
    }
}

const USAGE: &str = "usage: eval --repo PATH [--endpoint URL] [--task line|block|fix] \
[--samples N] [--seed N] [--context file[,...]] [--ext rs[,...]] [--prefix-lines N] \
[--suffix-lines N] [--keystroke] [--no-model] [--verbose]";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Task {
    Line,
    Block,
    Fix,
}

impl Task {
    fn name(self) -> &'static str {
        match self {
            Self::Line => "line",
            Self::Block => "block",
            Self::Fix => "fix",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ContextKind {
    File,
}

impl ContextKind {
    fn parse(name: &str) -> Result<Self, String> {
        match name {
            "file" => Ok(Self::File),
            other => Err(format!("unknown context `{other}`")),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::File => "file",
        }
    }
}

struct Args {
    repo: PathBuf,
    endpoint: String,
    task: Task,
    samples: usize,
    seed: u64,
    contexts: Vec<ContextKind>,
    extensions: Vec<String>,
    prefix_lines: Option<usize>,
    suffix_lines: Option<usize>,
    keystroke: bool,
    /// For the fix task: skip the model, to measure the fixes made without it.
    no_model: bool,
    verbose: bool,
}

impl Args {
    fn parse(mut args: impl Iterator<Item = String>) -> Result<Self, String> {
        let mut parsed = Self {
            repo: PathBuf::new(),
            endpoint: "http://127.0.0.1:8099".to_string(),
            task: Task::Line,
            samples: 100,
            seed: 7,
            contexts: vec![ContextKind::File],
            extensions: vec!["rs".to_string()],
            prefix_lines: None,
            suffix_lines: None,
            keystroke: false,
            no_model: false,
            verbose: false,
        };
        while let Some(flag) = args.next() {
            let mut value = || args.next().ok_or(format!("{flag} needs a value"));
            match flag.as_str() {
                "--repo" => parsed.repo = PathBuf::from(value()?),
                "--endpoint" => parsed.endpoint = value()?,
                "--task" => {
                    parsed.task = match value()?.as_str() {
                        "line" => Task::Line,
                        "block" => Task::Block,
                        "fix" => Task::Fix,
                        other => return Err(format!("unknown task `{other}`")),
                    }
                }
                "--samples" => parsed.samples = number(&value()?)?,
                "--seed" => parsed.seed = number(&value()?)? as u64,
                "--context" => {
                    parsed.contexts = value()?
                        .split(',')
                        .map(ContextKind::parse)
                        .collect::<Result<_, _>>()?
                }
                "--ext" => parsed.extensions = value()?.split(',').map(str::to_string).collect(),
                "--prefix-lines" => parsed.prefix_lines = Some(number(&value()?)?),
                "--suffix-lines" => parsed.suffix_lines = Some(number(&value()?)?),
                "--keystroke" => parsed.keystroke = true,
                "--verbose" => parsed.verbose = true,
                "--no-model" => parsed.no_model = true,
                other => return Err(format!("unknown flag `{other}`")),
            }
        }
        if parsed.repo.as_os_str().is_empty() {
            return Err("--repo is required".to_string());
        }
        Ok(parsed)
    }
}

fn number(text: &str) -> Result<usize, String> {
    text.parse()
        .map_err(|_| format!("`{text}` is not a number"))
}

/// A small deterministic generator, so a seed always picks the same spots.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound.max(1) as u64) as usize
    }
}

struct SourceFile {
    /// Relative to the project, as the model sees it.
    path: PathBuf,
    lines: Vec<String>,
}

fn source_files(repo: &Path, extensions: &[String]) -> Vec<SourceFile> {
    let mut files: Vec<SourceFile> = ignore::WalkBuilder::new(repo)
        .build()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_some_and(|kind| kind.is_file()))
        .filter(|entry| {
            entry
                .path()
                .extension()
                .is_some_and(|ext| extensions.iter().any(|wanted| ext == wanted.as_str()))
        })
        .filter_map(|entry| {
            let text = std::fs::read_to_string(entry.path()).ok()?;
            Some(SourceFile {
                path: entry
                    .path()
                    .strip_prefix(repo)
                    .unwrap_or(entry.path())
                    .to_path_buf(),
                lines: text.lines().map(str::to_string).collect(),
            })
        })
        .collect();
    files.sort_by(|a, b| a.path.cmp(&b.path));
    files
}

/// Code hidden from a file, and the file as the editor would hold it.
struct Spot {
    path: PathBuf,
    visible: TextBuffer,
    cursor: Pos,
    /// The hidden text, a line at a time. A line task's first line is the
    /// rest of the cursor line.
    want: Vec<String>,
    kind: &'static str,
}

/// Where tests start in a Rust file; spots stay above, in the code itself.
fn code_end(lines: &[String]) -> usize {
    lines
        .iter()
        .position(|line| line.trim() == "#[cfg(test)]")
        .unwrap_or(lines.len())
}

fn indent_of(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

impl Spot {
    /// The buffer and cursor just before the last character before the cursor
    /// was typed, if there is one on the cursor line.
    fn one_character_earlier(&self) -> Option<(TextBuffer, Pos)> {
        if self.cursor.col == 0 {
            return None;
        }
        let mut buffer = self.visible.clone();
        let start = Pos::new(self.cursor.line, self.cursor.col - 1);
        buffer.delete_range(start, self.cursor);
        Some((buffer, start))
    }
}

fn line_spots(files: &[SourceFile], samples: usize, rng: &mut Rng) -> Vec<Spot> {
    let mut candidates = Vec::new();
    for (file_index, file) in files.iter().enumerate() {
        for (line_index, line) in file.lines[..code_end(&file.lines)].iter().enumerate() {
            let code = line.trim();
            let worth_it = (8..=120).contains(&code.len())
                && code.chars().any(char::is_alphabetic)
                && !code.starts_with("//")
                && line_index > 20;
            if worth_it {
                candidates.push((file_index, line_index));
            }
        }
    }
    let mut spots = Vec::new();
    while spots.len() < samples && !candidates.is_empty() {
        let (file_index, line_index) = candidates.swap_remove(rng.below(candidates.len()));
        let file = &files[file_index];
        let line = &file.lines[line_index];
        let indent = indent_of(line);
        let chars: Vec<char> = line.chars().collect();
        let (column, kind) = match rng.below(10) {
            0..=3 => (indent, "line start"),
            4..=6 => {
                // After a space or punctuation, with something left to guess.
                let boundaries: Vec<usize> = (indent + 1..chars.len().saturating_sub(3))
                    .filter(|&column| !is_word(chars[column - 1]))
                    .filter(|&column| chars[column - 1] != ' ' || chars[column] != ' ')
                    .collect();
                if boundaries.is_empty() {
                    continue;
                }
                (boundaries[rng.below(boundaries.len())], "after punctuation")
            }
            _ => {
                // One to three letters into a word.
                let starts: Vec<usize> = (indent..chars.len().saturating_sub(4))
                    .filter(|&column| {
                        is_word(chars[column])
                            && (column == 0 || !is_word(chars[column - 1]))
                            && chars[column..column + 4].iter().all(|&c| is_word(c))
                    })
                    .collect();
                if starts.is_empty() {
                    continue;
                }
                (
                    starts[rng.below(starts.len())] + 1 + rng.below(3),
                    "mid-word",
                )
            }
        };
        let kept: String = chars[..column].iter().collect();
        let hidden: String = chars[column..].iter().collect();
        let mut lines = file.lines.clone();
        lines[line_index] = kept;
        spots.push(Spot {
            path: file.path.clone(),
            visible: TextBuffer::from_text(&(lines.join("\n") + "\n")),
            cursor: Pos::new(line_index, column),
            want: vec![hidden],
            kind,
        });
    }
    spots
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn block_spots(files: &[SourceFile], samples: usize, rng: &mut Rng) -> Vec<Spot> {
    let mut candidates = Vec::new();
    for (file_index, file) in files.iter().enumerate() {
        let lines = &file.lines;
        for index in 21..code_end(lines).saturating_sub(1) {
            if !lines[index - 1].trim_end().ends_with('{') || lines[index].trim().is_empty() {
                continue;
            }
            let base = indent_of(&lines[index - 1]);
            let mut end = index;
            while end < lines.len()
                && (lines[end].trim().is_empty() || indent_of(&lines[end]) > base)
            {
                end += 1;
            }
            while end > index && lines[end - 1].trim().is_empty() {
                end -= 1;
            }
            let body = end - index;
            if (2..=8).contains(&body) && lines[index..end].iter().all(|line| line.len() < 110) {
                candidates.push((file_index, index, end));
            }
        }
    }
    let mut spots = Vec::new();
    while spots.len() < samples && !candidates.is_empty() {
        let (file_index, start, end) = candidates.swap_remove(rng.below(candidates.len()));
        let file = &files[file_index];
        let indent = indent_of(&file.lines[start]);
        let mut lines = file.lines[..start].to_vec();
        lines.push(" ".repeat(indent));
        lines.extend_from_slice(&file.lines[end..]);
        spots.push(Spot {
            path: file.path.clone(),
            visible: TextBuffer::from_text(&(lines.join("\n") + "\n")),
            cursor: Pos::new(start, indent),
            want: file.lines[start..end].to_vec(),
            kind: "block",
        });
    }
    spots
}

struct SpotResult {
    kind: &'static str,
    exact: bool,
    first_line: bool,
    similarity: f64,
    empty: bool,
    balanced: bool,
    shorter: bool,
    prompt_tokens: u64,
    cached_tokens: u64,
    prompt_ms: f64,
    predicted_ms: f64,
    total_ms: f64,
}

fn score(
    task: Task,
    spot: &Spot,
    text: &str,
    completion: &Completion,
    elapsed: Duration,
) -> SpotResult {
    let got: Vec<&str> = text.split('\n').collect();
    let (got, want) = match task {
        Task::Line | Task::Fix => (
            got[0].trim_end().to_string(),
            spot.want[0].trim_end().to_string(),
        ),
        Task::Block => {
            let mut want = spot.want.clone();
            want[0] = want[0].trim_start().to_string();
            (
                text.trim_end().to_string(),
                want.join("\n").trim_end().to_string(),
            )
        }
    };
    let first = |text: &str| {
        text.split('\n')
            .next()
            .unwrap_or_default()
            .trim()
            .to_string()
    };
    let timings = completion.timings.unwrap_or_default();
    SpotResult {
        kind: spot.kind,
        exact: got == want,
        first_line: first(&got) == first(&want),
        similarity: similarity(&got, &want),
        empty: got.trim().is_empty(),
        balanced: ["{}", "()", "[]"].iter().all(|pair| {
            let mut chars = pair.chars();
            let (open, close) = (chars.next().unwrap(), chars.next().unwrap());
            got.matches(open).count() == got.matches(close).count()
        }),
        shorter: got.lines().count() < want.lines().count(),
        prompt_tokens: timings.prompt_tokens,
        cached_tokens: timings.cached_tokens,
        prompt_ms: timings.prompt_ms,
        predicted_ms: timings.predicted_ms,
        total_ms: elapsed.as_secs_f64() * 1000.0,
    }
}

/// 1 minus the edit distance over the longer length, by characters.
fn similarity(a: &str, b: &str) -> f64 {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }
    let mut previous: Vec<usize> = (0..=b.len()).collect();
    for (i, &ca) in a.iter().enumerate() {
        let mut current = vec![i + 1; b.len() + 1];
        for (j, &cb) in b.iter().enumerate() {
            current[j + 1] = (previous[j] + usize::from(ca != cb))
                .min(previous[j + 1] + 1)
                .min(current[j] + 1);
        }
        previous = current;
    }
    1.0 - previous[b.len()] as f64 / a.len().max(b.len()) as f64
}

/// How a line was spoilt for the fix task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Slip {
    None,
    Typo,
    Spacing,
}

impl Slip {
    fn name(self) -> &'static str {
        match self {
            Self::None => "as written",
            Self::Typo => "typo planted",
            Self::Spacing => "spacing slip",
        }
    }
}

/// Swaps two letters inside a word of four or more.
fn plant_typo(line: &str, rng: &mut Rng) -> Option<String> {
    let chars: Vec<char> = line.chars().collect();
    let mut words = Vec::new();
    let mut start = None;
    for (index, &c) in chars.iter().chain(std::iter::once(&' ')).enumerate() {
        match (is_word(c), start) {
            (true, None) => start = Some(index),
            (false, Some(first)) => {
                if index - first >= 4 {
                    words.push(first..index);
                }
                start = None;
            }
            _ => {}
        }
    }
    if words.is_empty() {
        return None;
    }
    let word = words[rng.below(words.len())].clone();
    let at = word.start + 1 + rng.below(word.len() - 2);
    if at + 1 >= word.end || chars[at] == chars[at + 1] {
        return None;
    }
    let mut spoilt = chars;
    spoilt.swap(at, at + 1);
    Some(spoilt.into_iter().collect())
}

/// Drops the space after a comma or around an `=`, or doubles one.
fn plant_spacing(line: &str, rng: &mut Rng) -> Option<String> {
    let indent = indent_of(line);
    let code = &line[indent..];
    let spots: Vec<usize> = code
        .match_indices(", ")
        .map(|(index, _)| index + 1)
        .chain(code.match_indices(" = ").map(|(index, _)| index))
        .collect();
    if spots.is_empty() {
        return None;
    }
    let at = indent + spots[rng.below(spots.len())];
    let mut spoilt = line.to_string();
    if rng.below(2) == 0 {
        spoilt.remove(at);
    } else {
        spoilt.insert(at, ' ');
    }
    Some(spoilt)
}

fn run_fixes(args: &Args, files: &[SourceFile], rng: &mut Rng) {
    let endpoint = Endpoint::parse(&args.endpoint).unwrap_or_else(|error| {
        eprintln!("{error}");
        std::process::exit(2);
    });
    let mut backend = HttpBackend::new(
        endpoint,
        Api::Infill,
        FimTemplate::Qwen,
        "",
        Duration::from_secs(60),
    );
    let defaults = AssistConfig::default();
    let limits = ContextLimits {
        prefix_lines: args.prefix_lines.unwrap_or(defaults.prefix_lines),
        suffix_lines: args.suffix_lines.unwrap_or(defaults.suffix_lines),
        ..ContextLimits::default()
    };
    let mut candidates = Vec::new();
    for (file_index, file) in files.iter().enumerate() {
        for (line_index, line) in file.lines[..code_end(&file.lines)].iter().enumerate() {
            let code = line.trim();
            if (12..=100).contains(&code.len()) && !code.starts_with("//") && line_index > 20 {
                candidates.push((file_index, line_index));
            }
        }
    }
    // Counts by slip and outcome: restored, another fix, or none.
    let mut tally: BTreeMap<(Slip, &str), usize> = BTreeMap::new();
    let mut totals: BTreeMap<Slip, usize> = BTreeMap::new();
    let mut covered_typos = 0;
    let mut taken = 0;
    while taken < args.samples && !candidates.is_empty() {
        let (file_index, line_index) = candidates.swap_remove(rng.below(candidates.len()));
        let file = &files[file_index];
        let original = &file.lines[line_index];
        let slip = [Slip::None, Slip::Typo, Slip::Spacing][taken % 3];
        let spoilt = match slip {
            Slip::None => Some(original.clone()),
            Slip::Typo => plant_typo(original, rng),
            Slip::Spacing => plant_spacing(original, rng),
        };
        let Some(spoilt) = spoilt else {
            continue;
        };
        let mut lines = file.lines.clone();
        lines[line_index] = spoilt.clone();
        let buffer = TextBuffer::from_text(&(lines.join("\n") + "\n"));
        let path = file.path.to_string_lossy().into_owned();
        let target = FixTarget {
            lines: line_index..line_index + 1,
            diagnostic: None,
        };
        let Some((context, plan)) = plan_fix(&buffer, &path, &target, &limits) else {
            continue;
        };
        taken += 1;
        // Measure candidate coverage separately from real fixes. The original
        // line stands in for a perfect confirmation, never a model answer.
        if args.no_model
            && slip == Slip::Typo
            && plan.confirmation().is_some()
            && plan
                .finish(None, Some(original), &context, 0, 0)
                .is_some_and(|fix| fix.text() == *original)
        {
            covered_typos += 1;
        }
        let request = CompletionRequest {
            path,
            context: context.clone(),
            extras: Vec::new(),
            n_predict: defaults.n_predict,
            max_predict_ms: defaults.max_predict_ms,
            stream: false,
        };
        let mut ask = |context: &redox_assist::CursorContext| {
            let request = CompletionRequest {
                context: context.clone(),
                ..request.clone()
            };
            match backend.complete(&request, &CancelToken::new()) {
                Ok(completion) => finish_completion(&completion, context),
                Err(error) => {
                    eprintln!("request failed: {error}");
                    std::process::exit(1);
                }
            }
        };
        let (answer, blind) = if args.no_model {
            (None, None)
        } else {
            let answer = ask(&context);
            let blind = plan.confirmation().and_then(ask);
            (answer, blind)
        };
        let fix = plan
            .finish(answer.as_deref(), blind.as_deref(), &context, 0, 0)
            .map(|fix| (fix.label(), fix.new));
        let outcome = match &fix {
            Some((_, new)) if new.join("\n") == *original => "restored",
            Some(_) => "other fix",
            None => "no fix",
        };
        *tally.entry((slip, outcome)).or_default() += 1;
        *totals.entry(slip).or_default() += 1;
        if args.verbose || outcome == "other fix" {
            println!(
                "{} {}:{} [{}]\n    was:  {:?}\n    sent: {:?}\n    got:  {:?}\n    fix:  {:?}",
                if outcome == "restored" { "✓" } else { "✗" },
                file.path.display(),
                line_index + 1,
                slip.name(),
                original.trim(),
                spoilt.trim(),
                answer.as_deref().unwrap_or("").trim(),
                fix.as_ref()
                    .map(|(label, new)| (label, new.join("⏎").trim().to_string())),
            );
        }
    }
    println!("\nfix task ({taken} lines)");
    if args.no_model
        && let Some(total) = totals.get(&Slip::Typo)
    {
        println!(
            "  {covered_typos}/{total} planted typos recoverable with perfect confirmation (no model run)"
        );
    }
    for (&slip, &total) in &totals {
        let share = |outcome| {
            100.0 * tally.get(&(slip, outcome)).copied().unwrap_or(0) as f64 / total as f64
        };
        println!(
            "  {:<13} n={:<4} restored {:>5.1}%  other fix {:>5.1}%  no fix {:>5.1}%",
            slip.name(),
            total,
            share("restored"),
            share("other fix"),
            share("no fix"),
        );
    }
}

fn print_spot(spot: &Spot, text: &str, result: &SpotResult) {
    let mark = if result.exact { "✓" } else { "✗" };
    println!(
        "{mark} {}:{} [{}] {:.0} ms\n    want: {:?}\n    got:  {:?}",
        spot.path.display(),
        spot.cursor.line + 1,
        spot.kind,
        result.total_ms,
        spot.want.join("\n"),
        text
    );
}

fn percent(results: &[&SpotResult], test: impl Fn(&SpotResult) -> bool) -> f64 {
    100.0 * results.iter().filter(|result| test(result)).count() as f64
        / results.len().max(1) as f64
}

fn median(mut values: Vec<f64>) -> f64 {
    values.sort_by(f64::total_cmp);
    values.get(values.len() / 2).copied().unwrap_or(0.0)
}

fn p90(mut values: Vec<f64>) -> f64 {
    values.sort_by(f64::total_cmp);
    values
        .get((values.len() * 9 / 10).min(values.len().saturating_sub(1)))
        .copied()
        .unwrap_or(0.0)
}

fn report(task: Task, context: &str, results: &[SpotResult]) {
    let all: Vec<&SpotResult> = results.iter().collect();
    println!("\ncontext: {context} ({} spots)", all.len());
    let mut groups: BTreeMap<&str, Vec<&SpotResult>> = BTreeMap::new();
    groups.insert("all", all.clone());
    if task == Task::Line {
        for result in results {
            groups.entry(result.kind).or_default().push(result);
        }
    }
    for (name, group) in &groups {
        let mut line = format!(
            "  {name:<18} n={:<4} exact {:>5.1}%  similarity {:>5.1}%  empty {:>4.1}%",
            group.len(),
            percent(group, |result| result.exact),
            100.0 * group.iter().map(|result| result.similarity).sum::<f64>()
                / group.len().max(1) as f64,
            percent(group, |result| result.empty),
        );
        if task == Task::Block {
            line.push_str(&format!(
                "  first line {:>5.1}%  balanced {:>5.1}%  shorter {:>5.1}%",
                percent(group, |result| result.first_line),
                percent(group, |result| result.balanced),
                percent(group, |result| result.shorter),
            ));
        }
        println!("{line}");
    }
    println!(
        "  prompt tokens: median {:.0} new, {:.0} cached | prompt {:.0} ms | generating {:.0} ms (p90 {:.0}) | total {:.0} ms (p90 {:.0})",
        median(
            all.iter()
                .map(|result| result.prompt_tokens as f64)
                .collect()
        ),
        median(
            all.iter()
                .map(|result| result.cached_tokens as f64)
                .collect()
        ),
        median(all.iter().map(|result| result.prompt_ms).collect()),
        median(all.iter().map(|result| result.predicted_ms).collect()),
        p90(all.iter().map(|result| result.predicted_ms).collect()),
        median(all.iter().map(|result| result.total_ms).collect()),
        p90(all.iter().map(|result| result.total_ms).collect()),
    );
}
