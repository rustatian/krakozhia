package store

import (
	"errors"
	"reflect"
	"strings"
	"testing"

	"github.com/rustatian/krakozhia/internal/secrets"
)

func TestNormalizeReviewCodeReferences_UnescapeSingleLineSnippet(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name    string
		snippet string
		want    string
	}{
		{
			name:    "double_escaped_multiline_go_snippet_with_apostrophe_and_quotes",
			snippet: `\t\t// might be nil if the user didn't set the metrics\n\t\tif p.temporal.tallyCloser != nil {\n\t\t\tif err := p.temporal.tallyCloser.Close(); err != nil {\n\t\t\t\tp.log.Error("failed to close tally metrics", "error", err)\n\t\t\t}\n\t\t}`,
			want: strings.Join([]string{
				"\t\t// might be nil if the user didn't set the metrics",
				"\t\tif p.temporal.tallyCloser != nil {",
				"\t\t\tif err := p.temporal.tallyCloser.Close(); err != nil {",
				"\t\t\t\tp.log.Error(\"failed to close tally metrics\", \"error\", err)",
				"\t\t\t}",
				"\t\t}",
			}, "\n"),
		},
		{
			name:    "preserves_string_and_char_escapes_while_unescaping_outer_layout",
			snippet: `\tfmt.Printf("hi\n")\n\tif ch == '\n' { return }`,
			want:    "\tfmt.Printf(\"hi\\n\")\n\tif ch == '\\n' { return }",
		},
		{
			name:    "unescapes_double_escaped_windows_crlf",
			snippet: `line1\r\n\tline2\r\n`,
			want:    "line1\n\tline2",
		},
		{
			name:    "unescapes_single_line_leading_tab",
			snippet: `\treturn err`,
			want:    "\treturn err",
		},
		{
			name:    "keeps_valid_single_line_string_escapes_unchanged",
			snippet: `fmt.Printf("hello\tworld\n")`,
			want:    `fmt.Printf("hello\tworld\n")`,
		},
		{
			name:    "keeps_already_multiline_snippet_unchanged",
			snippet: "\tif ok {\n\t\tfmt.Printf(\"hi\\n\")\n\t}",
			want:    "\tif ok {\n\t\tfmt.Printf(\"hi\\n\")\n\t}",
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got, err := normalizeReviewCodeReferences([]ReviewCodeReference{
				{
					FilePath:  "plugin.go",
					Symbol:    "Plugin.Stop",
					StartLine: 326,
					EndLine:   332,
					Snippet:   tc.snippet,
				},
			})
			if err != nil {
				t.Fatalf("normalizeReviewCodeReferences(%s): %v", tc.name, err)
			}
			if len(got) != 1 {
				t.Fatalf("got %d references, want 1", len(got))
			}
			if got[0].Snippet != tc.want {
				t.Fatalf("Snippet mismatch for %s:\ngot:  %q\nwant: %q", tc.name, got[0].Snippet, tc.want)
			}
		})
	}

	t.Run("secret_scan_runs_after_unescaping", func(t *testing.T) {
		t.Parallel()
		_, err := normalizeReviewCodeReferences([]ReviewCodeReference{
			{
				FilePath: "cfg.go",
				Snippet:  `\tconst tok = "` + "ghp_" + `ABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890"\n`,
			},
		})
		if _, ok := errors.AsType[*secrets.FindingsError](err); !ok {
			t.Fatalf("expected FindingsError, got %v", err)
		}
	})
}

func TestValidateAndNormalizeReviewFiles_BlobSHAs(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name       string
		beforeSHA  string
		afterSHA   string
		wantBefore string
		wantAfter  string
		wantErr    bool
	}{
		{
			name:       "trims_valid_shas",
			beforeSHA:  "  aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  ",
			afterSHA:   "\tbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\n",
			wantBefore: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
			wantAfter:  "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
		},
		{
			name:      "rejects_nul_byte_in_before_sha",
			beforeSHA: "abc\x00def",
			wantErr:   true,
		},
		{
			name:     "rejects_nul_byte_in_after_sha",
			afterSHA: "abc\x00def",
			wantErr:  true,
		},
		{
			name:     "rejects_oversized_sha",
			afterSHA: strings.Repeat("a", 129),
			wantErr:  true,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got, err := validateAndNormalizeReviewFiles([]ReviewFileInput{
				{
					Path:       "Cargo.lock",
					ChangeType: FileChangeModified,
					BeforeSHA:  tc.beforeSHA,
					AfterSHA:   tc.afterSHA,
				},
			})
			if tc.wantErr {
				if !errors.Is(err, ErrInvalidInput) {
					t.Fatalf("expected ErrInvalidInput for %s, got %v", tc.name, err)
				}
				return
			}
			if err != nil {
				t.Fatalf("validateAndNormalizeReviewFiles(%s): %v", tc.name, err)
			}
			if got[0].BeforeSHA != tc.wantBefore || got[0].AfterSHA != tc.wantAfter {
				t.Fatalf("SHAs = (%q, %q), want (%q, %q)", got[0].BeforeSHA, got[0].AfterSHA, tc.wantBefore, tc.wantAfter)
			}
		})
	}
}

func TestNormalizeEscapedNamespaces(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name  string
		input string
		want  string
	}{
		{
			name:  "quadruple_backslashes_in_diagram_group_title",
			input: `Temporal\\\\Internal\\\\Bridge Runtime Lifecycle (rapira serve)`,
			want:  `Temporal\Internal\Bridge Runtime Lifecycle (rapira serve)`,
		},
		{
			name:  "double_backslashes_in_multi_segment_namespace",
			input: `Temporal\\Internal\\Bridge\\Runtime`,
			want:  `Temporal\Internal\Bridge\Runtime`,
		},
		{
			name:  "double_backslashes_in_global_php_exception_classes",
			input: "Registers `BridgeException` (`\\\\RuntimeException`) and `DeadlockError` (`\\\\Error`)",
			want:  "Registers `BridgeException` (`\\RuntimeException`) and `DeadlockError` (`\\Error`)",
		},
		{
			name:  "leading_backslash_and_snake_case_function_call",
			input: "Calls `\\\\Rapira\\\\handle_request()`",
			want:  "Calls `\\Rapira\\handle_request()`",
		},
		{
			name:  "leading_backslash_multi_segment_class_constant",
			input: "class_exists(`\\\\Temporal\\\\Internal\\\\Bridge\\\\BridgeException::class`)",
			want:  "class_exists(`\\Temporal\\Internal\\Bridge\\BridgeException::class`)",
		},
		{
			name:  "three_plus_segment_namespace_with_lowercase_function",
			input: `Temporal\\Internal\\resolve`,
			want:  `Temporal\Internal\resolve`,
		},
		{
			name:  "mixed_double_and_single_separators",
			input: `Temporal\\Internal\Bridge`,
			want:  `Temporal\Internal\Bridge`,
		},
		{
			name:  "possessive_apostrophe_before_namespace",
			input: `rapira serve's Temporal\\Internal\\Bridge`,
			want:  `rapira serve's Temporal\Internal\Bridge`,
		},
		{
			name:  "backtick_possessive_apostrophe_before_namespace",
			input: "Under `rapira serve`'s `Temporal\\\\Internal\\\\Bridge`",
			want:  "Under `rapira serve`'s `Temporal\\Internal\\Bridge`",
		},
		{
			name:  "lone_quote_inside_backticks_does_not_block_later_namespaces",
			input: "The `\"` char and `Temporal\\\\Internal\\\\Bridge` and `\"` char",
			want:  "The `\"` char and `Temporal\\Internal\\Bridge` and `\"` char",
		},
		{
			name:  "fenced_code_blocks_preserved_verbatim",
			input: "Summary:\n```c\nINIT_NS_CLASS_ENTRY(ce, \"Temporal\\\\Internal\\\\Bridge\", \"Runtime\");\n// Temporal\\\\Internal\\\\Bridge\n```\nDone.",
			want:  "Summary:\n```c\nINIT_NS_CLASS_ENTRY(ce, \"Temporal\\\\Internal\\\\Bridge\", \"Runtime\");\n// Temporal\\\\Internal\\\\Bridge\n```\nDone.",
		},
		{
			name:  "double_quoted_string_literals_preserved",
			input: `INIT_NS_CLASS_ENTRY(ce, "Temporal\\Internal\\Bridge", "Runtime")`,
			want:  `INIT_NS_CLASS_ENTRY(ce, "Temporal\\Internal\\Bridge", "Runtime")`,
		},
		{
			name:  "single_quoted_string_literals_inside_backticks_preserved",
			input: "`class_exists('Temporal\\\\Internal\\\\Bridge\\\\Runtime')`",
			want:  "`class_exists('Temporal\\\\Internal\\\\Bridge\\\\Runtime')`",
		},
		{
			name:  "single_quoted_literal_starting_with_s_inside_backticks_preserved",
			input: "`echo 's Temporal\\\\Internal\\\\Bridge'`",
			want:  "`echo 's Temporal\\\\Internal\\\\Bridge'`",
		},
		{
			name:  "windows_unc_lowercase_preserved",
			input: `\\server\share\file`,
			want:  `\\server\share\file`,
		},
		{
			name:  "windows_unc_pascalcase_preserved",
			input: `\\Server\Share\file`,
			want:  `\\Server\Share\file`,
		},
		{
			name:  "windows_unc_mixed_case_preserved",
			input: `\\Server\share\file`,
			want:  `\\Server\share\file`,
		},
		{
			name:  "windows_drive_path_preserved",
			input: `C:\\Users\\Alice\\file.txt`,
			want:  `C:\\Users\\Alice\\file.txt`,
		},
		{
			name:  "regex_lower_escapes_preserved",
			input: `\\d+\\s+\\w+`,
			want:  `\\d+\\s+\\w+`,
		},
		{
			name:  "regex_upper_escapes_preserved",
			input: `\\S+\\D+\\W+`,
			want:  `\\S+\\D+\\W+`,
		},
		{
			name:  "uppercase_macro_and_token_names_preserved",
			input: `\\EOF and \\NULL and \\U0001F600`,
			want:  `\\EOF and \\NULL and \\U0001F600`,
		},
		{
			name:  "escaped_newlines_and_tabs_preserved",
			input: `foo\\nbar and Title\\nDetail and Hello\\tworld and a \\ b`,
			want:  `foo\\nbar and Title\\nDetail and Hello\\tworld and a \\ b`,
		},
		{
			name:  "already_clean_single_backslash_namespaces_unchanged",
			input: `Temporal\Internal\Bridge and \RuntimeException`,
			want:  `Temporal\Internal\Bridge and \RuntimeException`,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got := normalizeEscapedNamespaces(tc.input)
			if got != tc.want {
				t.Fatalf("normalizeEscapedNamespaces(%s) = %q, want %q", tc.name, got, tc.want)
			}
		})
	}
}

func TestNormalizeReviewDiagram_EscapedNamespaces(t *testing.T) {
	t.Parallel()

	in := &ReviewDiagram{
		Title:     `Temporal\\\\Internal\\\\Bridge Overview`,
		Subtitle:  "Registers `\\\\RuntimeException` and `Temporal\\\\Internal\\\\Bridge\\\\Runtime`",
		Direction: "lr",
		Groups: []ReviewDiagramGroup{
			{
				ID:    `Temporal\\Internal\\Bridge`,
				Title: `Temporal\\\\Internal\\\\Bridge Runtime Lifecycle (rapira serve)`,
				Tone:  "green",
			},
		},
		Nodes: []ReviewDiagramNode{
			{
				ID:     "node_1",
				Group:  `Temporal\\Internal\\Bridge`,
				Label:  `Temporal\\Internal\\Bridge\\Runtime`,
				Detail: "Throws `\\\\Error` when uninitialized; preserves \"Temporal\\\\Internal\\\\Bridge\".",
				Role:   "entry",
			},
			{
				ID:     "node_2",
				Group:  `Temporal\\Internal\\Bridge`,
				Label:  `Done`,
				Detail: `Clean node.`,
			},
		},
		Edges: []ReviewDiagramEdge{
			{
				From:  "node_1",
				To:    "node_2",
				Label: `returns \\RuntimeException`,
			},
		},
	}

	got, err := normalizeReviewDiagram(in)
	if err != nil {
		t.Fatalf("normalizeReviewDiagram: %v", err)
	}

	want := &ReviewDiagram{
		Title:     `Temporal\Internal\Bridge Overview`,
		Subtitle:  "Registers `\\RuntimeException` and `Temporal\\Internal\\Bridge\\Runtime`",
		Direction: "lr",
		Groups: []ReviewDiagramGroup{
			{
				ID:    `Temporal\\Internal\\Bridge`,
				Title: `Temporal\Internal\Bridge Runtime Lifecycle (rapira serve)`,
				Tone:  "green",
			},
		},
		Nodes: []ReviewDiagramNode{
			{
				ID:     "node_1",
				Group:  `Temporal\\Internal\\Bridge`,
				Label:  `Temporal\Internal\Bridge\Runtime`,
				Detail: "Throws `\\Error` when uninitialized; preserves \"Temporal\\\\Internal\\\\Bridge\".",
				Role:   "entry",
			},
			{
				ID:     "node_2",
				Group:  `Temporal\\Internal\\Bridge`,
				Label:  `Done`,
				Detail: `Clean node.`,
			},
		},
		Edges: []ReviewDiagramEdge{
			{
				From:  "node_1",
				To:    "node_2",
				Label: `returns \RuntimeException`,
			},
		},
	}

	if !reflect.DeepEqual(got, want) {
		t.Fatalf("normalizeReviewDiagram mismatch:\ngot:  %+v\nwant: %+v", got, want)
	}

	t.Run("rejects_secret_in_normalized_diagram_text", func(t *testing.T) {
		t.Parallel()
		_, err := normalizeReviewDiagram(&ReviewDiagram{
			Nodes: []ReviewDiagramNode{
				{
					ID:    "n1",
					Label: "token=" + "ghp_" + "ABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890",
				},
			},
		})
		if _, ok := errors.AsType[*secrets.FindingsError](err); !ok {
			t.Fatalf("expected FindingsError, got %v", err)
		}
	})
}
