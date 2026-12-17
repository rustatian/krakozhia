package secrets_test

import (
	"errors"
	"os"
	"strings"
	"testing"
	"unicode/utf8"

	"github.com/rustatian/krakozhia/internal/secrets"
)

func TestFormatRedactedError(t *testing.T) {
	t.Parallel()

	sec := "ghp_" + strings.Repeat("a", 36)
	cases := []struct {
		name     string
		runErr   error
		output   string
		maxRunes int
		want     string
		forbid   string
	}{
		{
			name:     "plain_error_excerpt",
			runErr:   os.ErrInvalid,
			output:   "build failed on step 1",
			maxRunes: secrets.DefaultErrorExcerptRunes,
			want:     "invalid argument: build failed on step 1",
		},
		{
			name:     "secret_bearing_output_redacted",
			runErr:   os.ErrInvalid,
			output:   "Bearer " + sec + " leaked",
			maxRunes: secrets.DefaultErrorExcerptRunes,
			want:     "[output redacted: matched secret rule]",
			forbid:   sec,
		},
		{
			name:     "secret_bearing_run_error_redacted",
			runErr:   errors.New("stream error: Bearer " + sec),
			output:   "",
			maxRunes: secrets.DefaultErrorExcerptRunes,
			want:     "[error redacted: matched secret rule]",
			forbid:   sec,
		},
		{
			name:     "truncates_by_unicode_runes",
			runErr:   os.ErrInvalid,
			output:   strings.Repeat("é", 40),
			maxRunes: 25,
			want:     "invalid argument: " + strings.Repeat("é", 7),
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got := secrets.FormatRedactedError(tc.runErr, tc.output, tc.maxRunes)
			if !strings.Contains(got, tc.want) {
				t.Fatalf("FormatRedactedError() = %q, want substring %q", got, tc.want)
			}
			if tc.forbid != "" && strings.Contains(got, tc.forbid) {
				t.Fatalf("FormatRedactedError() leaked secret: %q", got)
			}
			if utf8.RuneCountInString(got) > tc.maxRunes {
				t.Fatalf("rune count %d exceeds limit %d", utf8.RuneCountInString(got), tc.maxRunes)
			}
		})
	}
}
