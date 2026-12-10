package store

import (
	"errors"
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
