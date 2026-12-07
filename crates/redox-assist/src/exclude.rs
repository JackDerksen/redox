//! Files that must never reach the model.

use std::path::Path;

/// Glob patterns for files to keep out of prompts.
///
/// A pattern without `/` matches the file name; one with `/` matches the whole
/// path. `*` and `?` stop at `/`; `**` crosses it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExcludeList {
    patterns: Vec<String>,
}

impl ExcludeList {
    pub fn new(patterns: &[String]) -> Self {
        Self {
            patterns: patterns
                .iter()
                .map(|pattern| pattern.trim().replace('\\', "/"))
                .filter(|pattern| !pattern.is_empty())
                .collect(),
        }
    }

    pub fn matches(&self, path: &Path) -> bool {
        let full = path.to_string_lossy().replace('\\', "/");
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy())
            .unwrap_or_default();
        self.patterns.iter().any(|pattern| {
            if pattern.contains('/') {
                glob_match(pattern, &full)
            } else {
                glob_match(pattern, &name)
            }
        })
    }
}

fn glob_match(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    matches(&pattern, &text)
}

fn matches(pattern: &[char], text: &[char]) -> bool {
    match pattern {
        [] => text.is_empty(),
        ['*', '*', rest @ ..] => {
            // `**/` may also match no directories at all.
            let after_slash = rest.strip_prefix(&['/']).unwrap_or(rest);
            matches(after_slash, text) || (0..=text.len()).any(|skip| matches(rest, &text[skip..]))
        }
        ['*', rest @ ..] => (0..=text.len())
            .take_while(|&skip| skip == 0 || text[skip - 1] != '/')
            .any(|skip| matches(rest, &text[skip..])),
        ['?', rest @ ..] => text
            .split_first()
            .is_some_and(|(first, tail)| *first != '/' && matches(rest, tail)),
        [literal, rest @ ..] => text
            .split_first()
            .is_some_and(|(first, tail)| first == literal && matches(rest, tail)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AssistConfig;

    fn list(patterns: &[&str]) -> ExcludeList {
        ExcludeList::new(&patterns.iter().map(|p| p.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn name_patterns_match_the_file_name_anywhere() {
        let list = list(&[".env", ".env.*", "*.pem", "id_rsa*"]);
        assert!(list.matches(Path::new("/proj/.env")));
        assert!(list.matches(Path::new("/proj/app/.env.local")));
        assert!(list.matches(Path::new("certs/server.pem")));
        assert!(list.matches(Path::new("/home/me/.ssh/id_rsa.pub")));
        assert!(!list.matches(Path::new("/proj/src/env.rs")));
        assert!(!list.matches(Path::new("/proj/pem/readme.md")));
    }

    #[test]
    fn path_patterns_match_across_directories() {
        let list = list(&["**/secrets/**", "config/*.toml"]);
        assert!(list.matches(Path::new("/proj/secrets/key.txt")));
        assert!(list.matches(Path::new("secrets/deep/key.txt")));
        assert!(!list.matches(Path::new("/proj/secretsauce/key.txt")));
        assert!(list.matches(Path::new("config/app.toml")));
        assert!(!list.matches(Path::new("config/nested/app.toml")));
    }

    #[test]
    fn single_star_stays_in_one_component() {
        assert!(glob_match("a*c", "abc"));
        assert!(!glob_match("a*c", "a/c"));
        assert!(glob_match("a?c", "abc"));
        assert!(!glob_match("a?c", "a/c"));
        assert!(glob_match("a/**/c", "a/c"));
        assert!(glob_match("a/**/c", "a/b/d/c"));
    }

    #[test]
    fn default_config_keeps_secrets_out() {
        let list = ExcludeList::new(&AssistConfig::default().exclude);
        for path in [
            ".env",
            "deploy/.env.production",
            "tls.key",
            "a/secrets/b",
            ".npmrc",
        ] {
            assert!(list.matches(Path::new(path)), "{path}");
        }
        assert!(!list.matches(Path::new("src/main.rs")));
    }
}
