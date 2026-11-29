use std::fs;

use redox_lsp::lint::{
    parse_clang_format_output, parse_clippy_output, parse_compiler_output,
    parse_golangci_lint_text_output, parse_ruff_output, parse_zig_output,
};
use redox_lsp::{
    CompletionCandidate, DiagnosticSeverity, InsertTextFormat, ProviderId, SymbolInfoBlock,
    SymbolInfoKind, completion_snippet_expansion, file_uri, parse_code_action_response,
    parse_completion_response, parse_definition_response, parse_hover_response,
    parse_publish_diagnostics, parse_workspace_edit, workspace_root_for,
};
use serde_json::json;

#[test]
fn protocol_responses_parse_into_owned_models() {
    let completion = parse_completion_response(&json!({
        "result": {
            "itemDefaults": {
                "insertTextFormat": 2,
                "editRange": {
                    "start": { "line": 1, "character": 4 },
                    "end": { "line": 1, "character": 7 }
                }
            },
            "items": [{
                "label": "Ok",
                "insertText": "ignored",
                "textEditText": "Ok(${1:value})"
            }]
        }
    }));
    assert_eq!(completion.len(), 1);
    assert_eq!(completion[0].insert_text_format, InsertTextFormat::Snippet);
    assert_eq!(
        completion[0].text_edit.as_ref().unwrap().range.start.line,
        1
    );
    assert_eq!(
        completion[0].text_edit.as_ref().unwrap().new_text,
        "Ok(${1:value})"
    );

    let definition = parse_definition_response(&json!({
        "result": [{
            "uri": "file:///tmp/example.rs",
            "range": {
                "start": { "line": 4, "character": 2 },
                "end": { "line": 4, "character": 7 }
            }
        }]
    }))
    .unwrap();
    assert_eq!(definition.uri, "file:///tmp/example.rs");
    assert_eq!(definition.range.start.character, 2);
}

#[test]
fn diagnostics_preserve_related_information() {
    let (_, version, diagnostics) = parse_publish_diagnostics(&json!({
        "method": "textDocument/publishDiagnostics",
        "params": {
            "uri": "file:///tmp/example.rs",
            "version": 7,
            "diagnostics": [{
                "range": {
                    "start": { "line": 2, "character": 4 },
                    "end": { "line": 2, "character": 9 }
                },
                "severity": 1,
                "message": "type mismatch (see details)",
                "relatedInformation": [{
                    "location": {
                        "uri": "file:///tmp/source.rs",
                        "range": {
                            "start": { "line": 8, "character": 1 },
                            "end": { "line": 8, "character": 6 }
                        }
                    },
                    "message": "expected `usize` here"
                }]
            }]
        }
    }))
    .unwrap();

    assert_eq!(version, Some(7));
    assert_eq!(diagnostics[0].severity, DiagnosticSeverity::Error);
    assert_eq!(diagnostics[0].message, "type mismatch (see details)");
    assert_eq!(diagnostics[0].related_information.len(), 1);
    assert_eq!(
        diagnostics[0].related_information[0].location.uri,
        "file:///tmp/source.rs"
    );
    assert_eq!(
        diagnostics[0].related_information[0].message,
        "expected `usize` here"
    );
}

#[test]
fn snippets_derive_function_parameters_when_servers_omit_tabstops() {
    let mut item = CompletionCandidate {
        label: "DoThing".to_string(),
        detail: Some("func DoThing(ctx context.Context, name string) error".to_string()),
        label_detail: None,
        label_description: None,
        documentation: None,
        kind: Some("function".to_string()),
        filter_text: None,
        sort_text: None,
        insert_text: "DoThing()".to_string(),
        insert_text_format: InsertTextFormat::PlainText,
        text_edit: None,
        additional_text_edits: Vec::new(),
    };

    for signature in [
        "func DoThing(ctx context.Context, name string) error",
        "func DoThing(ctx context.Context, name ...string) error",
        "def DoThing(ctx: Context, name: str = 'default') -> None",
        "def DoThing(ctx: Context, name='default:value') -> None",
        "def DoThing(*ctx: Context, **name: str) -> None",
        "DoThing(ctx: Context, name?: string): void",
        "DoThing(ctx: Context, ...name: string[]): void",
        "DoThing(ctx: Context, name: string = 'default'): void",
    ] {
        item.detail = Some(signature.to_string());
        let expansion = completion_snippet_expansion(&item, &item.insert_text).unwrap();
        assert_eq!(expansion.text, "DoThing(ctx, name)", "{signature}");
        assert_eq!(expansion.placeholders.len(), 2);
        assert_eq!(
            (
                expansion.placeholders[0].start,
                expansion.placeholders[0].end
            ),
            (8, 11)
        );
    }
}

#[test]
fn snippets_expand_server_tabstops_without_signature_metadata() {
    let item = CompletionCandidate {
        label: "DoThing".to_string(),
        detail: None,
        label_detail: None,
        label_description: None,
        documentation: None,
        kind: Some("function".to_string()),
        filter_text: None,
        sort_text: None,
        insert_text: "DoThing($1, ${2:value})$0".to_string(),
        insert_text_format: InsertTextFormat::Snippet,
        text_edit: None,
        additional_text_edits: Vec::new(),
    };

    let expansion = completion_snippet_expansion(&item, &item.insert_text).unwrap();
    assert_eq!(expansion.text, "DoThing(, value)");
    assert_eq!(expansion.cursor_offset, Some(16));
    assert_eq!(
        expansion
            .placeholders
            .iter()
            .map(|placeholder| (placeholder.tabstop, placeholder.start, placeholder.end))
            .collect::<Vec<_>>(),
        vec![(1, 8, 8), (2, 10, 15)]
    );
}

#[test]
fn hover_and_code_actions_keep_structured_content() {
    let hover = parse_hover_response(&json!({
        "result": {
            "contents": [
                { "language": "rust", "value": "pub fn hover() -> bool" },
                { "kind": "markdown", "value": "Returns `true`.\n\n\n- Fast" }
            ]
        }
    }));
    assert_eq!(
        hover,
        vec![
            SymbolInfoBlock {
                kind: SymbolInfoKind::Code {
                    language: Some("rust".to_string()),
                },
                text: "pub fn hover() -> bool".to_string(),
            },
            SymbolInfoBlock {
                kind: SymbolInfoKind::Markdown,
                text: "Returns `true`.\n\n- Fast".to_string(),
            },
        ]
    );

    let actions = parse_code_action_response(&json!({
        "result": [
            {
                "title": "Import Debug",
                "kind": "quickfix",
                "isPreferred": true,
                "edit": {
                    "documentChanges": [{
                        "textDocument": { "uri": "file:///tmp/example.rs", "version": 1 },
                        "edits": [{
                            "range": {
                                "start": { "line": 0, "character": 0 },
                                "end": { "line": 0, "character": 0 }
                            },
                            "newText": "use std::fmt::Debug;\\n"
                        }]
                    }]
                }
            },
            { "title": "Disabled", "disabled": { "reason": "nope" } }
        ]
    }));
    assert_eq!(actions.len(), 1);
    assert!(actions[0].preferred);
    assert!(actions[0].edit.is_some());

    let edit = parse_workspace_edit(&json!({
        "documentChanges": [{
            "textDocument": { "uri": "file:///tmp/example.rs", "version": 1 },
            "edits": [{
                "range": {
                    "start": { "line": 1, "character": 2 },
                    "end": { "line": 1, "character": 5 }
                },
                "newText": "value"
            }]
        }]
    }))
    .unwrap();
    assert_eq!(edit.document_edits[0].edits[0].new_text, "value");
    assert_eq!(edit.document_edits[0].version, Some(1));

    assert!(
        parse_workspace_edit(&json!({
            "documentChanges": [
                {
                    "kind": "rename",
                    "oldUri": "file:///tmp/old.rs",
                    "newUri": "file:///tmp/new.rs"
                },
                {
                    "textDocument": { "uri": "file:///tmp/example.rs", "version": 1 },
                    "edits": [{
                        "range": {
                            "start": { "line": 1, "character": 2 },
                            "end": { "line": 1, "character": 5 }
                        },
                        "newText": "value"
                    }]
                }
            ]
        }))
        .is_none()
    );
}

#[test]
fn workspace_edits_prefer_document_changes_and_accept_unversioned_changes() {
    let edits = json!([{
        "range": {
            "start": { "line": 0, "character": 0 },
            "end": { "line": 0, "character": 0 }
        },
        "newText": "changed"
    }]);
    let changes = json!({ "file:///tmp/example.rs": edits });
    let unversioned = parse_workspace_edit(&json!({ "changes": changes })).unwrap();
    assert_eq!(unversioned.document_edits.len(), 1);
    assert_eq!(unversioned.document_edits[0].uri, "file:///tmp/example.rs");
    assert_eq!(unversioned.document_edits[0].version, None);
    assert_eq!(unversioned.document_edits[0].edits[0].new_text, "changed");
    let actions = parse_code_action_response(&json!({
        "result": [{ "title": "Unversioned edit", "edit": { "changes": changes } }]
    }));
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].edit.as_ref(), Some(&unversioned));
    assert!(
        parse_workspace_edit(&json!({ "changes": { "file:///tmp/a.rs": "invalid" } })).is_none()
    );

    for document in [
        json!({ "uri": "file:///tmp/other.rs", "version": 1 }),
        json!({ "uri": "file:///tmp/other.rs", "version": null }),
        json!({ "uri": "file:///tmp/other.rs" }),
    ] {
        let mut payload = json!({
            "documentChanges": [{ "textDocument": document, "edits": edits }]
        });
        let expected = parse_workspace_edit(&payload).unwrap();
        assert_eq!(
            expected.document_edits[0].version,
            document["version"].as_i64().map(|version| version as i32)
        );
        payload["changes"] = json!({ "file:///tmp/example.rs": [] });
        assert_eq!(parse_workspace_edit(&payload).as_ref(), Some(&expected));
        payload["changes"] = changes.clone();
        assert_eq!(parse_workspace_edit(&payload).as_ref(), Some(&expected));
        let actions = parse_code_action_response(&json!({
            "result": [{ "title": "Versioned edit", "edit": payload }]
        }));
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].edit.as_ref(), Some(&expected));
        payload["changes"] = json!({ "file:///tmp/example.rs": "invalid" });
        assert_eq!(parse_workspace_edit(&payload), Some(expected));
    }
    for document_changes in [json!(null), json!({}), json!([]), json!([{}])] {
        assert!(
            parse_workspace_edit(&json!({
                "documentChanges": document_changes, "changes": changes
            }))
            .is_none()
        );
    }
}

#[test]
fn workspace_and_linter_parsers_resolve_file_uris() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    let crate_directory = root.join("member");
    let source_directory = crate_directory.join("src");
    fs::create_dir_all(&source_directory).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"member\"]\n",
    )
    .unwrap();
    fs::write(
        crate_directory.join("Cargo.toml"),
        "[package]\nname = \"member\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    let rust_file = source_directory.join("lib.rs");
    fs::write(
        &rust_file,
        "pub fn demo() {\n    let unused_value = 42;\n}\n",
    )
    .unwrap();

    assert_eq!(
        workspace_root_for(
            &rust_file,
            &redox_lsp::provider_spec(ProviderId::RustAnalyzer).unwrap(),
            root,
        ),
        root
    );
    let rust_uri = file_uri(&rust_file).unwrap();
    let clippy = parse_clippy_output(
        br#"{"reason":"compiler-message","message":{"level":"warning","message":"unused variable","spans":[{"file_name":"member/src/lib.rs","line_start":2,"line_end":2,"column_start":9,"column_end":21,"is_primary":true}]}}"#,
        root,
    );
    assert_eq!(clippy[&rust_uri][0].start_line, 1);

    let python_file = root.join("example.py");
    fs::write(&python_file, "import os\n").unwrap();
    let ruff = parse_ruff_output(
        br#"[{"filename":"example.py","message":"unused","code":"F401","location":{"row":1,"column":8},"end_location":{"row":1,"column":10}}]"#,
        root,
    );
    assert_eq!(ruff[&file_uri(&python_file).unwrap()][0].start_line, 0);

    let go_file = root.join("lexer.go");
    fs::write(&go_file, "package main\n").unwrap();
    let golangci =
        parse_golangci_lint_text_output(b"lexer.go:1:1: package comment is missing\n", root);
    assert_eq!(golangci[&file_uri(&go_file).unwrap()][0].start_line, 0);

    let c_file = root.join("sample: file.c");
    fs::write(&c_file, "/*😁*/int x;\n").unwrap();
    let clang_format = parse_clang_format_output(
        b"sample: file.c:1:9: error: code should be clang-formatted [-Wclang-format-violations]\n    ^\ninvalid diagnostic\n",
        root,
    );
    let diagnostic = &clang_format[&file_uri(&c_file).unwrap()][0];
    assert_eq!(
        (
            diagnostic.start_line,
            diagnostic.start_utf16,
            diagnostic.end_utf16
        ),
        (0, 6, 7)
    );
    let kind = "clang-format".parse::<redox_lsp::LintRunnerKind>().unwrap();
    assert_eq!(
        redox_lsp::linter_spec(kind).unwrap().language_label,
        "C / C++"
    );
}

#[test]
fn swift_tools_resolve_workspaces_and_parse_style_diagnostics() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    let source_directory = root.join("Sources").join("App");
    fs::create_dir_all(&source_directory).unwrap();
    let path = source_directory.join("sample: file.swift");
    fs::write(&path, "let message=\"😁\"; let value=1\n").unwrap();
    let provider = redox_lsp::provider_spec("sourcekit-lsp".parse().unwrap()).unwrap();
    assert_eq!(
        provider.language_id_for(redox_lsp::Language::Swift),
        Some("swift")
    );
    assert_eq!(provider.language_id_for(redox_lsp::Language::Rust), None);
    for marker in ["Package.swift", "buildServer.json", ".bsp"] {
        fs::write(root.join(marker), "").unwrap();
        assert_eq!(
            workspace_root_for(&path, &provider, &source_directory),
            root
        );
        fs::remove_file(root.join(marker)).unwrap();
    }
    assert_eq!(workspace_root_for(&path, &provider, root), source_directory);
    let kind = "swift format".parse::<redox_lsp::LintRunnerKind>().unwrap();
    assert_eq!(
        redox_lsp::linter_spec(kind).unwrap().language_label,
        "Swift"
    );

    let diagnostics = parse_compiler_output(
        b"Sources/App/sample: file.swift:1:19: warning: [DoNotUseSemicolons] remove ';'\nSources/App/sample: file.swift:1:12: error: expected expression\ninvalid diagnostic\n",
        root,
    );
    let diagnostics = &diagnostics[&file_uri(&path).unwrap()];
    assert_eq!(diagnostics.len(), 2);
    assert_eq!(diagnostics[0].severity, DiagnosticSeverity::Warning);
    assert_eq!(diagnostics[0].message, "[DoNotUseSemicolons] remove ';'");
    assert_eq!(diagnostics[0].start_utf16, 16);
    assert_eq!(diagnostics[0].end_utf16, 17);
    assert_eq!(diagnostics[1].severity, DiagnosticSeverity::Error);
}

#[test]
fn zig_tools_resolve_workspaces_and_parse_byte_columns() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    let source_directory = root.join("src");
    fs::create_dir(&source_directory).unwrap();
    fs::write(root.join("build.zig"), "").unwrap();
    let path = source_directory.join("sample: file.zig");
    fs::write(&path, "const text = \"😁\"; var unused = true;\n").unwrap();

    let provider = redox_lsp::provider_spec("zls".parse().unwrap()).unwrap();
    assert_eq!(
        provider.language_id_for(redox_lsp::Language::Zig),
        Some("zig")
    );
    assert_eq!(provider.language_id_for(redox_lsp::Language::Rust), None);
    assert_eq!(
        workspace_root_for(&path, &provider, &source_directory),
        root
    );
    let kind = "zig".parse::<redox_lsp::LintRunnerKind>().unwrap();
    assert_eq!(redox_lsp::linter_spec(kind).unwrap().language_label, "Zig");

    let diagnostics = parse_zig_output(
        b"src/sample: file.zig:1:26: error: unused local variable\nconst text = \"...\"; var unused = true;\n                         ^~~~~~\nsrc/sample: file.zig:1:1: note: declared here\nsrc/sample: file.zig:0:0: error: invalid location\ninvalid diagnostic\n",
        root,
    );
    let diagnostics = &diagnostics[&file_uri(&path).unwrap()];
    assert_eq!(diagnostics.len(), 2);
    assert_eq!(diagnostics[0].message, "unused local variable");
    assert_eq!(diagnostics[0].severity, DiagnosticSeverity::Error);
    assert_eq!(diagnostics[0].start_line, 0);
    assert_eq!(diagnostics[0].start_utf16, 23);
    assert_eq!(diagnostics[0].end_utf16, 24);
    assert_eq!(diagnostics[1].severity, DiagnosticSeverity::Information);
    assert!(parse_zig_output(b"", root).is_empty());
}

#[test]
fn snippet_choices_and_escaped_braces_keep_their_initial_text() {
    let expansion = redox_lsp::expand(r"${1|one\,two,three|} ${2:a\}b} $0");
    assert_eq!(expansion.text, "one,two a}b ");
    assert_eq!(
        expansion
            .placeholders
            .iter()
            .map(|item| (item.tabstop, item.start, item.end))
            .collect::<Vec<_>>(),
        vec![(1, 0, 7), (2, 8, 11)]
    );
    assert_eq!(expansion.cursor_offset, Some(12));
}

#[test]
fn pull_diagnostic_reports_parse_full_results_only() {
    let full = redox_lsp::parse_document_diagnostic_response(&json!({
        "id": 4,
        "result": {
            "kind": "full",
            "items": [{
                "range": {
                    "start": { "line": 2, "character": 6 },
                    "end": { "line": 2, "character": 7 }
                },
                "severity": 1,
                "code": 2322,
                "source": "ts",
                "message": "Type 'string' is not assignable to type 'number'."
            }]
        }
    }))
    .unwrap();
    assert_eq!(full.len(), 1);
    assert_eq!(full[0].severity, DiagnosticSeverity::Error);
    assert_eq!((full[0].start_line, full[0].start_utf16), (2, 6));

    assert!(
        redox_lsp::parse_document_diagnostic_response(&json!({
            "id": 4, "result": { "kind": "unchanged", "resultId": "1" }
        }))
        .is_none()
    );
    assert!(
        redox_lsp::parse_document_diagnostic_response(&json!({
            "id": 4, "error": { "code": -32800, "message": "cancelled" }
        }))
        .is_none()
    );

    assert!(redox_lsp::server_supports_pull_diagnostics(&json!({
        "capabilities": { "diagnosticProvider": { "interFileDependencies": true } }
    })));
    assert!(!redox_lsp::server_supports_pull_diagnostics(&json!({
        "capabilities": {}
    })));
}

#[test]
fn native_typescript_workspaces_launch_the_built_in_tsc_server() {
    let directory = tempfile::tempdir().unwrap();
    let project = directory.path().join("apps").join("api");
    let package = directory.path().join("node_modules").join("typescript");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(package.join("bin")).unwrap();
    fs::create_dir_all(package.join("lib")).unwrap();
    fs::write(package.join("package.json"), r#"{"version":"7.0.2"}"#).unwrap();
    fs::write(package.join("bin").join("tsc"), "").unwrap();
    let provider = redox_lsp::provider_spec(ProviderId::TypeScriptLanguageServer).unwrap();

    let native = provider.command_for_workspace(&project);
    assert_eq!(
        native.executable,
        package.join("bin").join("tsc").to_string_lossy()
    );
    assert_eq!(native.args, ["--lsp", "--stdio"]);

    fs::write(package.join("lib").join("tsserver.js"), "").unwrap();
    assert_eq!(provider.command_for_workspace(&project), provider.command());

    let rust = redox_lsp::provider_spec(ProviderId::RustAnalyzer).unwrap();
    assert_eq!(rust.command_for_workspace(&project), rust.command());
}
