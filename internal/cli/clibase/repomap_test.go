package clibase

import (
	"path/filepath"
	"strings"
	"testing"
)

func TestRepoMapFlagSet(t *testing.T) {
	t.Parallel()

	krakozhiaDir := filepath.Join(t.TempDir(), "krakozhia")
	rapiraDir := filepath.Join(t.TempDir(), "rapira")

	cases := []struct {
		name    string
		inputs  []string
		want    map[string]string
		wantStr string
		wantErr string
	}{
		{
			name:   "valid_single_and_multiple_clean",
			inputs: []string{"rapira=" + rapiraDir + "//", "krakozhia=" + krakozhiaDir},
			want: map[string]string{
				"krakozhia": krakozhiaDir,
				"rapira":    rapiraDir,
			},
			wantStr: "krakozhia=" + krakozhiaDir + ",rapira=" + rapiraDir,
		},
		{
			name:    "missing_equals",
			inputs:  []string{"krakozhia"},
			wantErr: "expected project=/abs/path",
		},
		{
			name:    "relative_path_rejected",
			inputs:  []string{"krakozhia=relative/dir"},
			wantErr: "must be an absolute path",
		},
		{
			name:    "invalid_project_rejected",
			inputs:  []string{"bad/project=/tmp/dir"},
			wantErr: "invalid --repo-map project",
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			var flagVal RepoMapFlag
			var err error
			for _, in := range tc.inputs {
				err = flagVal.Set(in)
				if err != nil {
					break
				}
			}
			if tc.wantErr != "" {
				if err == nil || !strings.Contains(err.Error(), tc.wantErr) {
					t.Fatalf("err = %v, want substring %q", err, tc.wantErr)
				}
				return
			}
			if err != nil {
				t.Fatalf("unexpected err: %v", err)
			}
			if len(flagVal) != len(tc.want) {
				t.Fatalf("len = %d, want %d", len(flagVal), len(tc.want))
			}
			for k, wantV := range tc.want {
				if flagVal[k] != wantV {
					t.Fatalf("flagVal[%q] = %q, want %q", k, flagVal[k], wantV)
				}
			}
			if gotStr := flagVal.String(); gotStr != tc.wantStr {
				t.Fatalf("String() = %q, want %q", gotStr, tc.wantStr)
			}
			if gotType := flagVal.Type(); gotType != "project=/abs/path" {
				t.Fatalf("Type() = %q, want project=/abs/path", gotType)
			}
		})
	}
}
