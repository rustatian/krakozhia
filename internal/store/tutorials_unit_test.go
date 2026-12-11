package store

import (
	"errors"
	"strings"
	"testing"

	"github.com/rustatian/krakozhia/internal/secrets"
)

func TestValidateTutorialExternalURL(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name    string
		raw     string
		want    string
		wantErr error
	}{
		{
			name: "valid https URL",
			raw:  "  https://doc.rust-lang.org/std/sync/struct.OnceLock.html  ",
			want: "https://doc.rust-lang.org/std/sync/struct.OnceLock.html",
		},
		{
			name: "valid http URL",
			raw:  "http://localhost:8080/docs",
			want: "http://localhost:8080/docs",
		},
		{
			name:    "empty URL rejected",
			raw:     "   ",
			wantErr: ErrInvalidInput,
		},
		{
			name:    "javascript scheme rejected",
			raw:     "javascript:alert(1)",
			wantErr: ErrInvalidInput,
		},
		{
			name:    "data scheme rejected",
			raw:     "data:text/html,<script>alert(1)</script>",
			wantErr: ErrInvalidInput,
		},
		{
			name:    "file scheme rejected",
			raw:     "file:///etc/passwd",
			wantErr: ErrInvalidInput,
		},
		{
			name:    "missing host rejected",
			raw:     "https:///no-host",
			wantErr: ErrInvalidInput,
		},
		{
			name:    "control character rejected",
			raw:     "https://example.com/\npath",
			wantErr: ErrInvalidInput,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got, err := ValidateTutorialExternalURL(tc.raw)
			if tc.wantErr != nil {
				if !errors.Is(err, tc.wantErr) {
					t.Fatalf("expected error %v, got %v", tc.wantErr, err)
				}
				return
			}
			if err != nil {
				t.Fatalf("unexpected error: %v", err)
			}
			if got != tc.want {
				t.Fatalf("got %q, want %q", got, tc.want)
			}
		})
	}
}

func TestValidateAndNormalizeTutorialSteps(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name      string
		steps     []TutorialStepUploadInput
		wantErr   error
		wantSec   bool
	}{
		{
			name:    "empty step slice rejected",
			steps:   nil,
			wantErr: ErrInvalidInput,
		},
		{
			name: "non-sequential step index rejected",
			steps: []TutorialStepUploadInput{
				{StepIndex: 0, Title: "Init"},
				{StepIndex: 2, Title: "Skipped"},
			},
			wantErr: ErrInvalidInput,
		},
		{
			name: "duplicate step index rejected",
			steps: []TutorialStepUploadInput{
				{StepIndex: 0, Title: "Init"},
				{StepIndex: 0, Title: "Dup"},
			},
			wantErr: ErrInvalidInput,
		},
		{
			name: "path traversal rejected",
			steps: []TutorialStepUploadInput{
				{
					StepIndex: 0,
					Files: []TutorialStepFileInput{
						{Path: "../outside.go", ChangeType: FileChangeAdded, AfterContent: "package main\n"},
					},
				},
			},
			wantErr: ErrInvalidInput,
		},
		{
			name: "secret in step file rejected",
			steps: []TutorialStepUploadInput{
				{
					StepIndex: 0,
					Files: []TutorialStepFileInput{
						{
							Path:         "main.go",
							ChangeType:   FileChangeAdded,
							AfterContent: "const tok = \"ghp_" + strings.Repeat("a", 36) + "\"\n",
						},
					},
				},
			},
			wantSec: true,
		},
		{
			name: "out-of-order steps sorted when sequential",
			steps: []TutorialStepUploadInput{
				{StepIndex: 1, Title: "Step 1", Files: []TutorialStepFileInput{{Path: "main.go", ChangeType: FileChangeAdded, AfterContent: "package main\n"}}},
				{StepIndex: 0, Title: "Step 0", Files: []TutorialStepFileInput{{Path: "go.mod", ChangeType: FileChangeAdded, AfterContent: "module demo\n"}}},
			},
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got, err := validateAndNormalizeTutorialSteps(tc.steps)
			if tc.wantSec {
				if _, ok := errors.AsType[*secrets.FindingsError](err); !ok {
					t.Fatalf("expected FindingsError, got %v", err)
				}
				return
			}
			if tc.wantErr != nil {
				if !errors.Is(err, tc.wantErr) {
					t.Fatalf("expected error %v, got %v", tc.wantErr, err)
				}
				return
			}
			if err != nil {
				t.Fatalf("unexpected error: %v", err)
			}
			for i, st := range got {
				if st.StepIndex != i {
					t.Fatalf("step[%d].StepIndex = %d, want %d", i, st.StepIndex, i)
				}
			}
		})
	}
}

func TestValidateTutorialSectionsAndNotesBounds(t *testing.T) {
	t.Parallel()

	filesByStep := map[int]map[string]TutorialFile{
		0: {
			"src/main.rs": {
				StepIndex:    0,
				Path:         "src/main.rs",
				ChangeType:   FileChangeAdded,
				AfterContent: "fn main() {\n    println!(\"hi\");\n}\n",
			},
			"old.rs": {
				StepIndex:     0,
				Path:          "old.rs",
				ChangeType:    FileChangeDeleted,
				BeforeContent: "// removed\n",
			},
		},
	}

	sectionCases := []struct {
		name    string
		sec     TutorialSection
		wantErr error
	}{
		{
			name: "valid section slice",
			sec:  TutorialSection{ID: "0.1", Title: "Entry", FilePath: "src/main.rs", StartLine: 1, EndLine: 3},
		},
		{
			name: "command-only section without file path allowed",
			sec:  TutorialSection{ID: "0.0", Title: "Init repo", Command: "cargo init"},
		},
		{
			name:    "line range without file path rejected",
			sec:     TutorialSection{ID: "0.1", Title: "Bad", StartLine: 1, EndLine: 2},
			wantErr: ErrInvalidInput,
		},
		{
			name:    "end_line exceeding file lines rejected",
			sec:     TutorialSection{ID: "0.1", Title: "OOB", FilePath: "src/main.rs", StartLine: 1, EndLine: 4},
			wantErr: ErrInvalidInput,
		},
		{
			name:    "deleted file section rejected",
			sec:     TutorialSection{ID: "0.1", Title: "Deleted", FilePath: "old.rs", StartLine: 1, EndLine: 1},
			wantErr: ErrInvalidInput,
		},
	}

	for _, tc := range sectionCases {
		t.Run("section/"+tc.name, func(t *testing.T) {
			t.Parallel()
			_, err := validateAndNormalizeTutorialSections(0, []TutorialSection{tc.sec}, filesByStep[0])
			if tc.wantErr != nil {
				if !errors.Is(err, tc.wantErr) {
					t.Fatalf("expected %v, got %v", tc.wantErr, err)
				}
				return
			}
			if err != nil {
				t.Fatalf("unexpected error: %v", err)
			}
		})
	}

	noteCases := []struct {
		name    string
		note    TutorialNoteInput
		wantErr error
	}{
		{
			name: "valid note",
			note: TutorialNoteInput{StepIndex: 0, FilePath: "src/main.rs", StartLine: 2, EndLine: 2, Category: TutorialNoteCategoryInvariant, BodyMD: "Prints greeting."},
		},
		{
			name:    "invalid category rejected",
			note:    TutorialNoteInput{StepIndex: 0, FilePath: "src/main.rs", StartLine: 1, EndLine: 1, Category: "unknown", BodyMD: "x"},
			wantErr: ErrInvalidInput,
		},
		{
			name:    "out of bounds note rejected",
			note:    TutorialNoteInput{StepIndex: 0, FilePath: "src/main.rs", StartLine: 1, EndLine: 9, Category: TutorialNoteCategoryWhy, BodyMD: "x"},
			wantErr: ErrInvalidInput,
		},
	}

	for _, tc := range noteCases {
		t.Run("note/"+tc.name, func(t *testing.T) {
			t.Parallel()
			_, err := validateAndNormalizeTutorialNotes([]TutorialNoteInput{tc.note}, filesByStep)
			if tc.wantErr != nil {
				if !errors.Is(err, tc.wantErr) {
					t.Fatalf("expected %v, got %v", tc.wantErr, err)
				}
				return
			}
			if err != nil {
				t.Fatalf("unexpected error: %v", err)
			}
		})
	}
}
